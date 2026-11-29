//! Search request builders — port of `open-sse/handlers/search/callers.js`.
//!
//! One builder per dedicated search API, dispatched by provider id. A provider
//! the source has no builder for still works through the generic POST+bearer
//! shape (`buildSearchRequest`'s fallback) as long as its registry entry has a
//! `searchConfig`.

use serde_json::{json, Map, Value};

pub(super) struct Params {
    pub query: String,
    pub search_type: String,
    pub max_results: u64,
    pub token: String,
    pub country: Option<String>,
    pub language: Option<String>,
    pub time_range: Option<String>,
    pub offset: Option<i64>,
    pub domain_filter: Vec<String>,
    pub content_options: Value,
    pub provider_options: Value,
    pub provider_specific_data: Value,
}

/// The `{ url, init }` a builder produces.
#[derive(Debug)]
pub(super) struct BuiltRequest {
    pub provider: String,
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

impl BuiltRequest {
    fn new(provider: &str, url: String, method: &str) -> Self {
        BuiltRequest {
            provider: provider.to_string(),
            url,
            method: method.to_string(),
            headers: Vec::new(),
            body: None,
        }
    }
}

/// `parseDomainFilter` (`callers.js:41`).
fn parse_domain_filter(domain_filter: &[String]) -> (Vec<String>, Vec<String>) {
    let includes = domain_filter
        .iter()
        .filter(|d| !d.starts_with('-'))
        .cloned()
        .collect();
    let excludes = domain_filter
        .iter()
        .filter(|d| d.starts_with('-'))
        .map(|d| d.trim_start_matches('-').to_string())
        .collect();
    (includes, excludes)
}

/// `getProviderSetting` (`callers.js:54`) — `providerOptions` first, then the
/// connection's `providerSpecificData`.
fn provider_setting(params: &Params, key: &str) -> Option<String> {
    let read = |obj: &Value| -> Option<String> {
        obj.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    read(&params.provider_options).or_else(|| read(&params.provider_specific_data))
}

/// `resolveBaseUrl` (`callers.js:78`).
///
/// A client-supplied override is SSRF-hardened: http(s) only, then the literal
/// check, then the DNS-resolved check (the source calls `assertPublicUrl`, the
/// literal half; the resolved half runs on every outbound hop through
/// [`super::send_request`]'s caller, so both are covered here).
async fn resolve_base_url(config: &Value, params: &Params) -> Result<String, String> {
    let fallback = config
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let Some(override_url) = provider_setting(params, "baseUrl") else {
        return Ok(fallback.trim_end_matches('/').to_string());
    };

    let parsed = reqwest::Url::parse(&override_url)
        .map_err(|_| format!("Invalid baseUrl: {override_url}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("Invalid baseUrl protocol: {}", parsed.scheme()));
    }
    ssrf_guard_core::assert_public_url(&override_url).map_err(|e| e.to_string())?;
    ssrf_guard_core::assert_public_url_resolved_async(&override_url, |host| async move {
        use tokio::net::lookup_host;
        let mut addrs = Vec::new();
        if let Ok(iter) = lookup_host((host.as_str(), 0)).await {
            for a in iter {
                addrs.push(a.ip().to_string());
            }
        }
        addrs
    })
    .await
    .map_err(|e| e.to_string())?;

    Ok(override_url.trim_end_matches('/').to_string())
}

/// `toPageNumber` (`callers.js:102`).
fn page_number(offset: Option<i64>, max_results: u64) -> Option<i64> {
    let offset = offset.filter(|o| *o > 0)?;
    if max_results == 0 {
        return None;
    }
    Some(offset / max_results as i64 + 1)
}

/// A query string built the way `URLSearchParams` writes one (form encoding,
/// so a space is `+`). Pairs are appended in call order.
fn query_string(pairs: &[(&str, String)]) -> String {
    let mut url = reqwest::Url::parse("http://x/").expect("static base");
    {
        let mut qp = url.query_pairs_mut();
        for (k, v) in pairs {
            qp.append_pair(k, v);
        }
    }
    url.query().unwrap_or("").to_string()
}

fn with_query(base: &str, pairs: &[(&str, String)]) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}{}", query_string(pairs))
}

fn json_body(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{}".into())
}

/// `buildSearchRequest` (`callers.js:474`).
pub(super) async fn build_search_request(
    provider_id: &str,
    config: &Value,
    params: &Params,
) -> Result<BuiltRequest, String> {
    match provider_id {
        "serper" => serper(config, params).await,
        "brave-search" => brave(config, params).await,
        "perplexity" => perplexity(config, params).await,
        "exa" => exa(config, params).await,
        "tavily" => tavily(config, params).await,
        "google-pse" => google_pse(config, params).await,
        "linkup" => linkup(config, params).await,
        "searchapi" => searchapi(config, params).await,
        "youcom" => youcom(config, params).await,
        "searxng" => searxng(config, params).await,
        "xquik" => xquik(config, params).await,
        "tinyfish" => tinyfish(config, params).await,
        "ollama-search" => ollama_search(config, params).await,
        "glm" => glm(config, params).await,
        _ => generic(provider_id, config, params).await,
    }
}

/// Whether `provider_id` has a dedicated builder (the fallback shape counts
/// only when the registry gives it a `baseUrl`).
/// The 14 dedicated builders; the dispatch test asserts coverage.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn build_sync_supported(provider_id: &str) -> bool {
    matches!(
        provider_id,
        "serper"
            | "brave-search"
            | "perplexity"
            | "exa"
            | "tavily"
            | "google-pse"
            | "linkup"
            | "searchapi"
            | "youcom"
            | "searxng"
            | "xquik"
            | "tinyfish"
            | "ollama-search"
            | "glm"
    )
}

// --------------------------------------------------------------- builders

async fn serper(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    let endpoint = if p.search_type == "news" {
        "/news"
    } else {
        "/search"
    };
    let mut body = Map::new();
    body.insert("q".into(), json!(p.query));
    body.insert("num".into(), json!(p.max_results));
    if let Some(country) = &p.country {
        body.insert("gl".into(), json!(country.to_lowercase()));
    }
    if let Some(language) = &p.language {
        body.insert("hl".into(), json!(language));
    }
    let mut req = BuiltRequest::new("serper", format!("{base}{endpoint}"), "POST");
    req.headers = vec![
        ("Content-Type".into(), "application/json".into()),
        ("X-API-Key".into(), p.token.clone()),
    ];
    req.body = Some(json_body(&Value::Object(body)));
    Ok(req)
}

async fn brave(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    let endpoint = if p.search_type == "news" {
        "/news/search"
    } else {
        "/web/search"
    };
    let mut pairs = vec![("q", p.query.clone()), ("count", p.max_results.to_string())];
    if let Some(country) = &p.country {
        pairs.push(("country", country.clone()));
    }
    if let Some(language) = &p.language {
        pairs.push(("search_lang", language.clone()));
    }
    let mut req = BuiltRequest::new(
        "brave-search",
        with_query(&format!("{base}{endpoint}"), &pairs),
        "GET",
    );
    req.headers = vec![
        ("Accept".into(), "application/json".into()),
        ("X-Subscription-Token".into(), p.token.clone()),
    ];
    Ok(req)
}

async fn perplexity(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    let mut body = Map::new();
    body.insert("query".into(), json!(p.query));
    body.insert("max_results".into(), json!(p.max_results));
    if let Some(country) = &p.country {
        body.insert("country".into(), json!(country));
    }
    if let Some(language) = &p.language {
        body.insert("search_language_filter".into(), json!([language]));
    }
    if !p.domain_filter.is_empty() {
        body.insert("search_domain_filter".into(), json!(p.domain_filter));
    }
    let mut req = BuiltRequest::new("perplexity", base, "POST");
    req.headers = vec![
        ("Content-Type".into(), "application/json".into()),
        ("Authorization".into(), format!("Bearer {}", p.token)),
    ];
    req.body = Some(json_body(&Value::Object(body)));
    Ok(req)
}

async fn exa(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    let (includes, excludes) = parse_domain_filter(&p.domain_filter);
    let mut body = Map::new();
    body.insert("query".into(), json!(p.query));
    body.insert("numResults".into(), json!(p.max_results));
    body.insert("type".into(), json!("auto"));
    body.insert("text".into(), json!(true));
    body.insert("highlights".into(), json!(true));
    if !includes.is_empty() {
        body.insert("includeDomains".into(), json!(includes));
    }
    if !excludes.is_empty() {
        body.insert("excludeDomains".into(), json!(excludes));
    }
    if p.search_type == "news" {
        body.insert("category".into(), json!("news"));
    }
    let mut req = BuiltRequest::new("exa", base, "POST");
    req.headers = vec![
        ("Content-Type".into(), "application/json".into()),
        ("x-api-key".into(), p.token.clone()),
    ];
    req.body = Some(json_body(&Value::Object(body)));
    Ok(req)
}

async fn tavily(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    let (includes, excludes) = parse_domain_filter(&p.domain_filter);
    let mut body = Map::new();
    body.insert("query".into(), json!(p.query));
    body.insert("max_results".into(), json!(p.max_results));
    body.insert(
        "topic".into(),
        json!(if p.search_type == "news" {
            "news"
        } else {
            "general"
        }),
    );
    if !includes.is_empty() {
        body.insert("include_domains".into(), json!(includes));
    }
    if !excludes.is_empty() {
        body.insert("exclude_domains".into(), json!(excludes));
    }
    if let Some(country) = &p.country {
        body.insert("country".into(), json!(country));
    }
    let mut req = BuiltRequest::new("tavily", base, "POST");
    req.headers = vec![
        ("Content-Type".into(), "application/json".into()),
        ("Authorization".into(), format!("Bearer {}", p.token)),
    ];
    req.body = Some(json_body(&Value::Object(body)));
    Ok(req)
}

async fn google_pse(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    let cx = provider_setting(p, "cx");
    if p.token.is_empty() || cx.is_none() {
        return Err("Google Programmable Search requires both apiKey and cx".into());
    }
    let mut pairs = vec![
        ("key", p.token.clone()),
        ("cx", cx.unwrap_or_default()),
        ("q", p.query.clone()),
        ("num", p.max_results.min(10).to_string()),
    ];
    if let Some(country) = &p.country {
        pairs.push(("gl", country.to_lowercase()));
    }
    if let Some(language) = &p.language {
        pairs.push(("hl", language.clone()));
    }
    if let Some(range) = &p.time_range {
        if range != "any" {
            let restrict = match range.as_str() {
                "day" => Some("d1"),
                "week" => Some("w1"),
                "month" => Some("m1"),
                "year" => Some("y1"),
                _ => None,
            };
            if let Some(r) = restrict {
                pairs.push(("dateRestrict", r.to_string()));
            }
        }
    }
    if let Some(offset) = p.offset.filter(|o| *o > 0) {
        pairs.push(("start", (offset + 1).min(91).to_string()));
    }
    let mut req = BuiltRequest::new("google-pse", with_query(&base, &pairs), "GET");
    req.headers = vec![("Accept".into(), "application/json".into())];
    Ok(req)
}

async fn linkup(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    if p.token.is_empty() {
        return Err("Linkup Search requires an API key".into());
    }
    let (includes, excludes) = parse_domain_filter(&p.domain_filter);
    let depth = provider_setting(p, "depth")
        .filter(|d| matches!(d.as_str(), "fast" | "standard" | "deep"))
        .unwrap_or_else(|| "standard".into());

    let mut body = Map::new();
    body.insert("q".into(), json!(p.query));
    body.insert("depth".into(), json!(depth));
    body.insert("outputType".into(), json!("searchResults"));
    body.insert("maxResults".into(), json!(p.max_results));
    if !includes.is_empty() {
        body.insert("includeDomains".into(), json!(includes));
    }
    if !excludes.is_empty() {
        body.insert("excludeDomains".into(), json!(excludes));
    }
    if let Some(range) = &p.time_range {
        if range != "any" {
            // `today` is UTC, and the arithmetic is in UTC days.
            let today = chrono::Utc::now().date_naive();
            let from = match range.as_str() {
                "day" => today - chrono::Days::new(1),
                "week" => today - chrono::Days::new(7),
                "month" => shift_months(today, -1),
                "year" => shift_years(today, -1),
                _ => today,
            };
            body.insert(
                "fromDate".into(),
                json!(from.format("%Y-%m-%d").to_string()),
            );
            body.insert("toDate".into(), json!(today.format("%Y-%m-%d").to_string()));
        }
    }
    let mut req = BuiltRequest::new("linkup", base, "POST");
    req.headers = vec![
        ("Content-Type".into(), "application/json".into()),
        ("Authorization".into(), format!("Bearer {}", p.token)),
    ];
    req.body = Some(json_body(&Value::Object(body)));
    Ok(req)
}

/// `setUTCMonth(getUTCMonth() + n)` with JS's day-overflow clamp semantics.
fn shift_months(date: chrono::NaiveDate, months: i32) -> chrono::NaiveDate {
    use chrono::Datelike;
    let mut year = date.year();
    let mut month = date.month() as i32 + months;
    while month < 1 {
        month += 12;
        year -= 1;
    }
    while month > 12 {
        month -= 12;
        year += 1;
    }
    let day = date.day();
    let last = last_day_of_month(year, month as u32);
    chrono::NaiveDate::from_ymd_opt(year, month as u32, day.min(last)).unwrap_or(date)
}

fn shift_years(date: chrono::NaiveDate, years: i32) -> chrono::NaiveDate {
    use chrono::Datelike;
    let year = date.year() + years;
    let month = date.month();
    let last = last_day_of_month(year, month);
    chrono::NaiveDate::from_ymd_opt(year, month, date.day().min(last)).unwrap_or(date)
}

fn last_day_of_month(year: i32, month: u32) -> u32 {
    use chrono::Datelike;
    let (next_y, next_m) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    chrono::NaiveDate::from_ymd_opt(next_y, next_m, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(28)
}

async fn searchapi(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    if p.token.is_empty() {
        return Err("SearchAPI requires an API key".into());
    }
    let mut pairs = vec![
        (
            "engine",
            if p.search_type == "news" {
                "google_news".to_string()
            } else {
                "google".to_string()
            },
        ),
        ("q", p.query.clone()),
        ("api_key", p.token.clone()),
    ];
    if let Some(country) = &p.country {
        pairs.push(("gl", country.to_lowercase()));
    }
    if let Some(language) = &p.language {
        pairs.push(("hl", language.clone()));
    }
    if let Some(page) = page_number(p.offset, p.max_results) {
        pairs.push(("page", page.to_string()));
    }
    let mut req = BuiltRequest::new("searchapi", with_query(&base, &pairs), "GET");
    req.headers = vec![("Accept".into(), "application/json".into())];
    Ok(req)
}

async fn youcom(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    if p.token.is_empty() {
        return Err("You.com Search requires an API key".into());
    }
    let (includes, excludes) = parse_domain_filter(&p.domain_filter);
    let mut pairs = vec![
        ("query", p.query.clone()),
        ("count", p.max_results.min(100).to_string()),
    ];
    if let Some(range) = &p.time_range {
        if range != "any" {
            pairs.push(("freshness", range.clone()));
        }
    }
    if let Some(offset) = p.offset.filter(|o| *o > 0) {
        if p.max_results > 0 {
            pairs.push((
                "offset",
                ((offset / p.max_results as i64).min(9)).to_string(),
            ));
        }
    }
    if let Some(country) = &p.country {
        pairs.push(("country", country.clone()));
    }
    if let Some(language) = &p.language {
        pairs.push(("language", language.clone()));
    }
    if !includes.is_empty() {
        pairs.push(("include_domains", includes.join(",")));
    }
    if !excludes.is_empty() {
        pairs.push(("exclude_domains", excludes.join(",")));
    }
    let full_page = p
        .content_options
        .get("full_page")
        .map(db_repos::js_truthy)
        .unwrap_or(false);
    if full_page {
        pairs.push((
            "livecrawl",
            if p.search_type == "news" {
                "news"
            } else {
                "web"
            }
            .to_string(),
        ));
        let format = p
            .content_options
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("");
        pairs.push((
            "livecrawl_formats",
            if format == "markdown" {
                "markdown"
            } else {
                "html"
            }
            .to_string(),
        ));
    }
    let mut req = BuiltRequest::new("youcom", with_query(&base, &pairs), "GET");
    req.headers = vec![
        ("Accept".into(), "application/json".into()),
        ("X-API-Key".into(), p.token.clone()),
    ];
    Ok(req)
}

async fn searxng(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    let url = if base.ends_with("/search") {
        base
    } else {
        format!("{base}/search")
    };
    let mut pairs = vec![
        ("q", p.query.clone()),
        ("format", "json".to_string()),
        (
            "categories",
            if p.search_type == "news" {
                "news"
            } else {
                "general"
            }
            .to_string(),
        ),
    ];
    if let Some(language) = &p.language {
        pairs.push(("language", language.clone()));
    }
    if let Some(range) = &p.time_range {
        if range != "any" {
            pairs.push(("time_range", range.clone()));
        }
    }
    if let Some(page) = page_number(p.offset, p.max_results) {
        pairs.push(("pageno", page.to_string()));
    }
    let mut req = BuiltRequest::new("searxng", with_query(&url, &pairs), "GET");
    req.headers = vec![("Accept".into(), "application/json".into())];
    Ok(req)
}

async fn xquik(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    if p.token.is_empty() {
        return Err("Xquik requires an API key".into());
    }
    let query_type = provider_setting(p, "queryType");
    if let Some(qt) = &query_type {
        if !matches!(qt.as_str(), "Latest" | "Top") {
            return Err("Xquik queryType must be Latest or Top".into());
        }
    }
    let mut pairs = vec![("q", p.query.clone()), ("limit", p.max_results.to_string())];
    if let Some(cursor) = provider_setting(p, "cursor") {
        pairs.push(("cursor", cursor));
    }
    if let Some(qt) = query_type {
        pairs.push(("queryType", qt));
    }
    if let Some(language) = &p.language {
        pairs.push(("language", language.clone()));
    }
    let mut req = BuiltRequest::new("xquik", with_query(&base, &pairs), "GET");
    req.headers = vec![
        ("Accept".into(), "application/json".into()),
        ("x-api-key".into(), p.token.clone()),
    ];
    Ok(req)
}

async fn tinyfish(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    if !matches!(p.search_type.as_str(), "web" | "news" | "research_paper") {
        return Err("Unsupported TinyFish search type".into());
    }
    let mut pairs = vec![("query", p.query.clone())];
    if p.search_type != "web" {
        pairs.push(("domain_type", p.search_type.clone()));
    }
    if let Some(country) = &p.country {
        pairs.push(("location", country.clone()));
    }
    if let Some(language) = &p.language {
        pairs.push(("language", language.clone()));
    }
    let (includes, excludes) = parse_domain_filter(&p.domain_filter);
    if !includes.is_empty() {
        pairs.push(("include_domains", includes.join(",")));
    }
    if !excludes.is_empty() {
        pairs.push(("exclude_domains", excludes.join(",")));
    }
    if let Some(offset) = p.offset.filter(|o| *o > 0) {
        if offset >= 110 {
            return Err("TinyFish search offset exceeds available pages".into());
        }
        if offset % 10 + p.max_results as i64 > 10 {
            return Err("TinyFish search offset and max_results must fit within one page".into());
        }
        pairs.push(("page", (offset / 10).to_string()));
    }
    // Key-bearing endpoint stays fixed: a client baseUrl override must never
    // receive the API key.
    let base = config
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut req = BuiltRequest::new("tinyfish", with_query(&base, &pairs), "GET");
    req.headers = vec![
        ("Accept".into(), "application/json".into()),
        ("X-API-Key".into(), p.token.clone()),
    ];
    Ok(req)
}

async fn ollama_search(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    let mut body = Map::new();
    body.insert("query".into(), json!(p.query));
    body.insert("max_results".into(), json!(p.max_results));
    if let Some(country) = &p.country {
        body.insert("country".into(), json!(country));
    }
    if let Some(language) = &p.language {
        body.insert("language".into(), json!(language));
    }
    let mut req = BuiltRequest::new("ollama-search", base, "POST");
    req.headers = vec![("Content-Type".into(), "application/json".into())];
    if !p.token.is_empty() {
        req.headers
            .push(("Authorization".into(), format!("Bearer {}", p.token)));
    }
    req.body = Some(json_body(&Value::Object(body)));
    Ok(req)
}

async fn glm(config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    // JSON-RPC envelope around the MCP tool call.
    let body = json!({
        "jsonrpc": "2.0",
        "id": format!("9r-{}", chrono::Utc::now().timestamp_millis()),
        "method": "tools/call",
        "params": {
            "name": "web_search_prime",
            "arguments": { "search_query": p.query, "count": p.max_results },
        },
    });
    let mut req = BuiltRequest::new("glm", base, "POST");
    req.headers = vec![("Content-Type".into(), "application/json".into())];
    if !p.token.is_empty() {
        req.headers
            .push(("Authorization".into(), format!("Bearer {}", p.token)));
    }
    req.body = Some(json_body(&body));
    Ok(req)
}

async fn generic(provider_id: &str, config: &Value, p: &Params) -> Result<BuiltRequest, String> {
    let base = resolve_base_url(config, p).await?;
    let body = json!({
        "query": p.query,
        "max_results": p.max_results,
        "search_type": p.search_type,
    });
    let method = config
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("POST");
    let mut req = BuiltRequest::new(provider_id, base, method);
    req.headers = vec![("Content-Type".into(), "application/json".into())];
    if !p.token.is_empty() {
        req.headers
            .push(("Authorization".into(), format!("Bearer {}", p.token)));
    }
    req.body = Some(json_body(&body));
    Ok(req)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(offset: Option<i64>, max_results: u64) -> Params {
        Params {
            query: "q".into(),
            search_type: "web".into(),
            max_results,
            token: "t".into(),
            country: None,
            language: None,
            time_range: None,
            offset,
            domain_filter: Vec::new(),
            content_options: Value::Null,
            provider_options: Value::Null,
            provider_specific_data: Value::Null,
        }
    }

    #[test]
    fn domain_filter_splits_on_dash_prefix() {
        let (inc, exc) = parse_domain_filter(&[
            "a.com".into(),
            "-b.com".into(),
            "c.com".into(),
            "-d.com".into(),
        ]);
        assert_eq!(inc, vec!["a.com", "c.com"]);
        assert_eq!(exc, vec!["b.com", "d.com"]);
    }

    #[test]
    fn page_number_matches_floor_plus_one() {
        assert_eq!(page_number(None, 10), None);
        assert_eq!(page_number(Some(0), 10), None);
        assert_eq!(page_number(Some(10), 10), Some(2));
        assert_eq!(page_number(Some(9), 10), Some(1));
    }

    #[test]
    fn query_string_uses_form_encoding() {
        assert_eq!(query_string(&[("q", "a b".into())]), "q=a+b");
    }

    #[tokio::test]
    async fn google_pse_requires_cx() {
        let config = json!({"baseUrl": "https://www.googleapis.com/customsearch/v1"});
        let err = google_pse(&config, &params(None, 5)).await.unwrap_err();
        assert_eq!(
            err,
            "Google Programmable Search requires both apiKey and cx"
        );
    }

    #[tokio::test]
    async fn tinyfish_keeps_the_registry_endpoint() {
        let config = json!({"baseUrl": "https://api.tinyfish.ai/v1/search"});
        let mut p = params(None, 5);
        p.provider_options = json!({"baseUrl": "https://evil.example"});
        let req = tinyfish(&config, &p).await.unwrap();
        assert!(req.url.starts_with("https://api.tinyfish.ai/v1/search"));
    }

    #[tokio::test]
    async fn client_override_is_ssrf_gated() {
        let config = json!({"baseUrl": "https://api.example.com"});
        let mut p = params(None, 5);
        p.provider_options = json!({"baseUrl": "http://127.0.0.1:8080"});
        assert!(resolve_base_url(&config, &p).await.is_err());
    }

    #[tokio::test]
    async fn client_override_must_be_http_scheme() {
        let config = json!({"baseUrl": "https://api.example.com"});
        let mut p = params(None, 5);
        p.provider_options = json!({"baseUrl": "file:///etc/passwd"});
        let err = resolve_base_url(&config, &p).await.unwrap_err();
        assert!(err.contains("Invalid baseUrl protocol"), "{err}");
    }

    #[test]
    fn month_shift_clamps_the_day() {
        let jan31 = chrono::NaiveDate::from_ymd_opt(2026, 1, 31).unwrap();
        assert_eq!(
            shift_months(jan31, -1),
            chrono::NaiveDate::from_ymd_opt(2025, 12, 31).unwrap()
        );
        let mar31 = chrono::NaiveDate::from_ymd_opt(2024, 3, 31).unwrap();
        assert_eq!(
            shift_months(mar31, -1),
            chrono::NaiveDate::from_ymd_opt(2024, 2, 29).unwrap()
        );
    }
}
