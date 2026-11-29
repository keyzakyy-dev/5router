//! Search response normalizers — port of
//! `open-sse/handlers/search/normalizers.js`.
//!
//! Every provider reply is mapped into the one unified `SearchResult` shape.
//! A provider with no normalizer yields an empty list (the source has no
//! generic fallback here — the generic *builder* still has one, but its reply
//! would normalize to zero results, so the registry never pairs the two).

use serde_json::{json, Map, Value};

/// A `makeResult(...)` input, all optional the way the JS object literal is.
#[derive(Default)]
struct Item {
    title: Option<String>,
    url: String,
    snippet: Option<String>,
    score: Option<f64>,
    published_at: Option<Value>,
    favicon_url: Option<Value>,
    author: Option<Value>,
    image_url: Option<Value>,
    source_type: Option<Value>,
    full_text: Option<String>,
    text_format: Option<String>,
}

/// `normalizeSearchResponse` result.
pub(super) struct Normalized {
    pub results: Vec<Value>,
    pub total_results: Value,
    pub pagination: Option<Value>,
}

impl Normalized {
    fn simple(results: Vec<Value>, total: Value) -> Self {
        Normalized {
            results,
            total_results: total,
            pagination: None,
        }
    }

    /// `simple` with `total = data.length` — the common case, kept as one call
    /// because the length has to be read before the vec moves.
    fn simple_len(results: Vec<Value>) -> Self {
        let total = json!(results.len());
        Normalized::simple(results, total)
    }
}

fn now_iso() -> String {
    js_date_core::iso_from_millis(chrono::Utc::now().timestamp_millis() as f64).unwrap_or_default()
}

fn js_str(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_string)
}

/// `a || b` — JS truthiness on the left, so an empty string or `null` falls
/// through (`normalizers.js` uses `||` on almost every field).
fn first_truthy<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    a.filter(|v| db_repos::js_truthy(v)).or(b)
}

/// `s || ""` for a string field.
fn or_empty(value: Option<&Value>) -> String {
    js_str(value.filter(|v| db_repos::js_truthy(v))).unwrap_or_default()
}

/// `s || fallback` for a string field.
fn or_str(value: Option<&Value>, fallback: &str) -> String {
    js_str(value.filter(|v| db_repos::js_truthy(v))).unwrap_or_else(|| fallback.into())
}

/// `item.published_at || null` — a present string wins, everything else is null.
fn js_or_null(value: Option<&Value>) -> Value {
    match value {
        Some(v) if db_repos::js_truthy(v) => v.clone(),
        _ => Value::Null,
    }
}

/// `makeResult` (`normalizers.js:8`).
fn make_result(provider_id: &str, item: Item, idx: usize, now: &str) -> Value {
    let url = item.url;
    let snippet = item.snippet.unwrap_or_default();

    let mut metadata = Map::new();
    // `item.author || null` — passed through, never stringified.
    metadata.insert("author".into(), js_or_null(item.author.as_ref()));
    metadata.insert("language".into(), Value::Null);
    metadata.insert("source_type".into(), js_or_null(item.source_type.as_ref()));
    metadata.insert("image_url".into(), js_or_null(item.image_url.as_ref()));

    let content = item
        .full_text
        .filter(|t| !t.is_empty())
        .map(|text| {
            json!({
                "format": item.text_format.unwrap_or_else(|| "text".into()),
                "text": text,
                "length": utils_core::utf16::len(&text),
            })
        })
        .unwrap_or(Value::Null);

    let mut out = Map::new();
    out.insert("title".into(), json!(item.title.unwrap_or_default()));
    out.insert("url".into(), json!(url));
    if !url.is_empty() {
        out.insert("display_url".into(), json!(display_url(&url)));
    }
    out.insert("snippet".into(), json!(snippet));
    out.insert("position".into(), json!(idx + 1));
    out.insert(
        "score".into(),
        match item.score {
            Some(n) if n.is_finite() => json!(n.clamp(0.0, 1.0)),
            _ => Value::Null,
        },
    );
    out.insert(
        "published_at".into(),
        js_or_null(item.published_at.as_ref()),
    );
    out.insert("favicon_url".into(), js_or_null(item.favicon_url.as_ref()));
    out.insert("content".into(), content);
    out.insert("metadata".into(), Value::Object(metadata));
    out.insert(
        "citation".into(),
        json!({ "provider": provider_id, "retrieved_at": now, "rank": idx + 1 }),
    );
    out.insert("provider_raw".into(), Value::Null);
    Value::Object(out)
}

/// `url.replace(/^https?:\/\/(www\.)?/, "").split("?")[0]`.
fn display_url(url: &str) -> String {
    let stripped = url
        .strip_prefix("http://www.")
        .or_else(|| url.strip_prefix("https://www."))
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    stripped.split('?').next().unwrap_or(stripped).to_string()
}

fn results_of(data: &Value, key: &str) -> Option<Vec<Value>> {
    data.get(key).and_then(Value::as_array).cloned()
}

/// A `number|null` total.
fn number_total(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Number(n)) => Value::Number(n.clone()),
        _ => Value::Null,
    }
}

/// A JS `Number(x)` on a string-or-number total.
fn parsed_total(value: Option<&Value>) -> Value {
    let n = match value {
        Some(Value::Number(n)) => n.as_f64(),
        Some(s @ Value::String(_)) => Some(db_repos::js_number(s)),
        _ => None,
    };
    match n.filter(|v| v.is_finite()) {
        Some(v) => json!(v),
        None => Value::Null,
    }
}

/// `normalizeSearchResponse(providerId, data, query, searchType)`
/// (`normalizers.js:319`).
pub(super) fn normalize(provider_id: &str, data: &Value, search_type: &str) -> Normalized {
    match provider_id {
        "serper" => serper(data, search_type),
        "brave-search" => brave(data, search_type),
        "perplexity" => simple_list(
            data,
            "results",
            "perplexity",
            |item| Item {
                title: js_str(item.get("title")),
                url: js_str(item.get("url")).unwrap_or_default(),
                snippet: js_str(item.get("snippet")),
                published_at: first_truthy(item.get("date"), item.get("last_updated")).cloned(),
                ..Item::default()
            },
            true,
        ),
        "exa" => simple_list(
            data,
            "results",
            "exa",
            |item| Item {
                title: js_str(item.get("title")),
                url: js_str(item.get("url")).unwrap_or_default(),
                // `item.highlights?.[0] || item.text?.slice(0, 300) || ""`
                snippet: Some(
                    js_str(
                        item.get("highlights")
                            .and_then(Value::as_array)
                            .and_then(|a| a.first()),
                    )
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        // JS `slice` counts UTF-16 units, not chars.
                        item.get("text")
                            .and_then(Value::as_str)
                            .map(|t| t[..utils_core::utf16::unit_to_byte(t, 300)].to_string())
                    })
                    .unwrap_or_default(),
                ),
                score: item.get("score").and_then(Value::as_f64),
                published_at: item.get("publishedDate").cloned(),
                favicon_url: item.get("favicon").cloned(),
                author: item.get("author").cloned(),
                image_url: item.get("image").cloned(),
                full_text: js_str(item.get("text")),
                text_format: Some("text".into()),
                ..Item::default()
            },
            true,
        ),
        "tavily" => simple_list(
            data,
            "results",
            "tavily",
            |item| Item {
                title: js_str(item.get("title")),
                url: js_str(item.get("url")).unwrap_or_default(),
                snippet: Some(js_str(item.get("content")).unwrap_or_default()),
                score: item.get("score").and_then(Value::as_f64),
                published_at: item.get("published_date").cloned(),
                full_text: js_str(item.get("raw_content")),
                text_format: Some("text".into()),
                ..Item::default()
            },
            true,
        ),
        "tinyfish" => tinyfish(data),
        "google-pse" => google_pse(data),
        "linkup" => simple_list(
            data,
            "results",
            "linkup",
            |item| Item {
                title: Some(or_empty(first_truthy(item.get("name"), item.get("title")))),
                url: js_str(item.get("url")).unwrap_or_default(),
                snippet: Some(or_empty(first_truthy(
                    item.get("content"),
                    item.get("snippet"),
                ))),
                source_type: Some(json!(or_str(item.get("type"), "web"))),
                image_url: first_truthy(item.get("image_url"), item.get("imageUrl")).cloned(),
                full_text: js_str(item.get("content")),
                text_format: Some("text".into()),
                ..Item::default()
            },
            true,
        ),
        "searchapi" => searchapi(data),
        "youcom" => youcom(data, search_type),
        "searxng" => simple_list(
            data,
            "results",
            "searxng",
            |item| Item {
                title: js_str(item.get("title")),
                url: js_str(item.get("url")).unwrap_or_default(),
                snippet: Some(or_empty(first_truthy(
                    item.get("content"),
                    item.get("snippet"),
                ))),
                published_at: first_truthy(item.get("publishedDate"), item.get("published_date"))
                    .cloned(),
                source_type: item
                    .get("engines")
                    .and_then(Value::as_array)
                    .map(|a| {
                        Value::String(
                            a.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", "),
                        )
                    })
                    .or_else(|| first_truthy(item.get("engine"), item.get("category")).cloned()),
                image_url: first_truthy(item.get("thumbnail"), item.get("img_src")).cloned(),
                ..Item::default()
            },
            true,
        ),
        "xquik" => xquik(data),
        "ollama-search" => ollama_search(data),
        "glm" => glm(data),
        _ => Normalized::simple(Vec::new(), Value::Null),
    }
}

/// The common "map every item of one array, total = results.len()" shape.
fn simple_list(
    data: &Value,
    key: &str,
    provider_id: &str,
    f: impl Fn(&Value) -> Item,
    total_is_len: bool,
) -> Normalized {
    let Some(items) = results_of(data, key) else {
        return Normalized::simple(Vec::new(), Value::Null);
    };
    let now = now_iso();
    let results: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| make_result(provider_id, f(item), idx, &now))
        .collect();
    let total = if total_is_len {
        json!(results.len())
    } else {
        Value::Null
    };
    Normalized::simple(results, total)
}

fn serper(data: &Value, search_type: &str) -> Normalized {
    let now = now_iso();
    let key = if search_type == "news" {
        "news"
    } else {
        "organic"
    };
    let Some(items) = results_of(data, key) else {
        return Normalized::simple(Vec::new(), Value::Null);
    };
    let results = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            make_result(
                "serper",
                Item {
                    title: js_str(item.get("title")),
                    url: js_str(item.get("link")).unwrap_or_default(),
                    snippet: Some(or_empty(first_truthy(
                        item.get("snippet"),
                        item.get("description"),
                    ))),
                    published_at: item.get("date").cloned(),
                    ..Item::default()
                },
                idx,
                &now,
            )
        })
        .collect();
    Normalized::simple(
        results,
        number_total(data.pointer("/searchParameters/totalResults")),
    )
}

fn brave(data: &Value, search_type: &str) -> Normalized {
    let now = now_iso();
    // `searchType === "news" ? data.news || data : data.web`
    let container = if search_type == "news" {
        data.get("news")
            .filter(|v| db_repos::js_truthy(v))
            .unwrap_or(data)
    } else {
        data.get("web").unwrap_or(&Value::Null)
    };
    let Some(items) = results_of(container, "results") else {
        return Normalized::simple(Vec::new(), Value::Null);
    };
    let results = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            make_result(
                "brave-search",
                Item {
                    title: js_str(item.get("title")),
                    url: js_str(item.get("url")).unwrap_or_default(),
                    snippet: js_str(item.get("description")),
                    published_at: first_truthy(item.get("page_age"), item.get("age")).cloned(),
                    favicon_url: first_truthy(
                        item.pointer("/meta_url/favicon"),
                        item.get("favicon"),
                    )
                    .cloned(),
                    ..Item::default()
                },
                idx,
                &now,
            )
        })
        .collect();
    // `container?.totalCount ?? null` — nullish, so a 0 total survives.
    Normalized::simple(
        results,
        container.get("totalCount").cloned().unwrap_or(Value::Null),
    )
}

fn tinyfish(data: &Value) -> Normalized {
    let now = now_iso();
    let items = results_of(data, "results").unwrap_or_default();
    let results = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            make_result(
                "tinyfish",
                Item {
                    title: js_str(item.get("title")),
                    url: js_str(item.get("url")).unwrap_or_default(),
                    snippet: js_str(item.get("snippet")),
                    published_at: item.get("date").cloned(),
                    source_type: item
                        .get("publisher")
                        .filter(|v| db_repos::js_truthy(v))
                        .cloned(),
                    author: item.get("authors").and_then(Value::as_array).map(|a| {
                        Value::String(
                            a.iter()
                                .map(|v| {
                                    v.as_str()
                                        .map(str::to_string)
                                        .unwrap_or_else(|| v.to_string())
                                })
                                .collect::<Vec<_>>()
                                .join(", "),
                        )
                    }),
                    ..Item::default()
                },
                idx,
                &now,
            )
        })
        .collect();
    Normalized::simple(
        results,
        data.get("total_results").cloned().unwrap_or(Value::Null),
    )
}

fn google_pse(data: &Value) -> Normalized {
    let now = now_iso();
    let items = data
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let results = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let image = first_truthy(
                item.pointer("/pagemap/cse_image/0/src"),
                first_truthy(
                    item.pointer("/pagemap/cse_thumbnail/0/src"),
                    item.pointer("/pagemap/metatags/0/og:image"),
                ),
            )
            .cloned();
            make_result(
                "google-pse",
                Item {
                    title: js_str(item.get("title")),
                    url: js_str(item.get("link")).unwrap_or_default(),
                    snippet: js_str(item.get("snippet")),
                    image_url: image,
                    ..Item::default()
                },
                idx,
                &now,
            )
        })
        .collect();
    let raw = data
        .pointer("/searchInformation/totalResults")
        .filter(|v| !v.is_null())
        .or_else(|| data.pointer("/queries/request/0/totalResults"));
    Normalized::simple(results, parsed_total(raw))
}

fn searchapi(data: &Value) -> Normalized {
    let now = now_iso();
    let items = data
        .get("organic_results")
        .and_then(Value::as_array)
        .or_else(|| data.get("top_stories").and_then(Value::as_array))
        .cloned()
        .unwrap_or_default();
    let results: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            make_result(
                "searchapi",
                Item {
                    title: js_str(item.get("title")),
                    url: js_str(item.get("link")).unwrap_or_default(),
                    snippet: Some(or_empty(first_truthy(
                        item.get("snippet"),
                        item.get("description"),
                    ))),
                    published_at: first_truthy(item.get("date"), item.get("published_at")).cloned(),
                    favicon_url: item.get("favicon").cloned(),
                    author: item.get("source").cloned(),
                    image_url: item.get("thumbnail").cloned(),
                    ..Item::default()
                },
                idx,
                &now,
            )
        })
        .collect();
    // `raw = search_information.total_results`; a missing value falls back to len.
    let raw = data.pointer("/search_information/total_results");
    let total = match parsed_total(raw) {
        Value::Null => json!(results.len()),
        n => n,
    };
    Normalized::simple(results, total)
}

fn youcom(data: &Value, search_type: &str) -> Normalized {
    let now = now_iso();
    let container = data.get("results").filter(|v| v.is_object());
    let section = container
        .and_then(|c| {
            c.get(if search_type == "news" { "news" } else { "web" })
                .and_then(Value::as_array)
        })
        .cloned()
        .unwrap_or_default();
    let results = section
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let first_snippet = item
                .get("snippets")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().find(|v| v.is_string()))
                .and_then(Value::as_str)
                .map(str::to_string);
            let markdown = js_str(item.get("markdown"));
            let html = js_str(item.get("html"));
            let has_livecrawl = markdown.is_some() || html.is_some();
            let livecrawl_text = markdown.clone().or(html);
            let livecrawl_format = if markdown.is_some() {
                Some("markdown".to_string())
            } else {
                Some("html".to_string())
            };
            make_result(
                "youcom",
                Item {
                    title: js_str(item.get("title")),
                    url: js_str(item.get("url")).unwrap_or_default(),
                    snippet: Some(
                        first_snippet
                            .or_else(|| js_str(item.get("description")))
                            .unwrap_or_default(),
                    ),
                    published_at: item.get("page_age").cloned(),
                    favicon_url: item.get("favicon_url").cloned(),
                    image_url: item.get("thumbnail_url").cloned(),
                    source_type: Some(json!(search_type)),
                    full_text: livecrawl_text,
                    text_format: if has_livecrawl {
                        livecrawl_format
                    } else {
                        None
                    },
                    ..Item::default()
                },
                idx,
                &now,
            )
        })
        .collect();
    Normalized::simple_len(results)
}

fn xquik(data: &Value) -> Normalized {
    let now = now_iso();
    let items = data
        .get("tweets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let results = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let username = item
                .pointer("/author/username")
                .and_then(Value::as_str)
                .unwrap_or("");
            let author_name = item
                .pointer("/author/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let tweet_id = match item.get("id") {
                Some(Value::String(s)) => s.clone(),
                Some(other) if other.is_number() => other.to_string(),
                _ => String::new(),
            };
            let url = if !username.is_empty() && !tweet_id.is_empty() {
                format!(
                    "https://x.com/{}/status/{}",
                    encode_uri_component(username),
                    encode_uri_component(&tweet_id)
                )
            } else if !tweet_id.is_empty() {
                format!(
                    "https://x.com/i/web/status/{}",
                    encode_uri_component(&tweet_id)
                )
            } else {
                String::new()
            };
            let author = if !username.is_empty() {
                format!("@{username}")
            } else {
                author_name.to_string()
            };
            let title = if author.is_empty() {
                "X post".to_string()
            } else {
                format!("{author} on X")
            };
            let image_url = item
                .get("media")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().find_map(|m| js_str(m.get("mediaUrl"))));
            let text = js_str(item.get("text"));
            make_result(
                "xquik",
                Item {
                    title: Some(title),
                    url,
                    snippet: Some(text.clone().unwrap_or_default()),
                    published_at: item.get("createdAt").cloned().filter(|v| v.is_string()),
                    author: if author.is_empty() {
                        None
                    } else {
                        Some(json!(author))
                    },
                    image_url: image_url.map(Value::String),
                    source_type: Some(json!("x_post")),
                    full_text: text,
                    text_format: Some("text".into()),
                    ..Item::default()
                },
                idx,
                &now,
            )
        })
        .collect();
    // `typeof data.next_cursor === "string" && data.next_cursor ? … : null`
    let next_cursor = data
        .get("next_cursor")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| json!(s))
        .unwrap_or(Value::Null);
    Normalized {
        results,
        total_results: Value::Null,
        pagination: Some(json!({
            "has_more": data.get("has_next_page").and_then(Value::as_bool) == Some(true),
            "next_cursor": next_cursor,
        })),
    }
}

fn ollama_search(data: &Value) -> Normalized {
    let now = now_iso();
    let items = data
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| data.as_array().cloned())
        .unwrap_or_default();
    let results = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            make_result(
                "ollama-search",
                Item {
                    title: js_str(item.get("title")),
                    url: js_str(item.get("url")).unwrap_or_default(),
                    snippet: Some(or_empty(first_truthy(
                        item.get("content"),
                        item.get("snippet"),
                    ))),
                    full_text: js_str(item.get("content")),
                    text_format: Some("text".into()),
                    published_at: item.get("published_at").cloned(),
                    source_type: item.get("source").cloned(),
                    ..Item::default()
                },
                idx,
                &now,
            )
        })
        .collect();
    Normalized::simple_len(results)
}

fn glm(data: &Value) -> Normalized {
    let now = now_iso();
    // MCP envelope: `{ result: { content: [{ type: "text", text: "<json>" }] } }`
    let text_content = data
        .pointer("/result/content/0/text")
        .and_then(Value::as_str);
    let payload = match text_content {
        Some(text) => serde_json::from_str::<Value>(text).unwrap_or(json!({})),
        None => data.clone(),
    };
    let items = payload
        .get("results")
        .and_then(Value::as_array)
        .or_else(|| payload.get("news").and_then(Value::as_array))
        .or_else(|| payload.as_array())
        .cloned()
        .unwrap_or_default();
    let results = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            make_result(
                "glm",
                Item {
                    title: js_str(item.get("title")),
                    url: or_empty(first_truthy(item.get("link"), item.get("url"))),
                    snippet: Some(js_str(item.get("content")).unwrap_or_default()),
                    published_at: first_truthy(item.get("publish_date"), item.get("published_at"))
                        .cloned(),
                    favicon_url: item.get("icon").cloned(),
                    source_type: item.get("media").cloned(),
                    ..Item::default()
                },
                idx,
                &now,
            )
        })
        .collect();
    Normalized::simple_len(results)
}

/// `encodeURIComponent` — unreserved chars stay, everything else is UTF-8 %XX.
fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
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
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_url_strips_scheme_www_and_query() {
        assert_eq!(
            display_url("https://www.example.com/a/b?q=1"),
            "example.com/a/b"
        );
        assert_eq!(display_url("http://example.com/x"), "example.com/x");
        assert_eq!(display_url("https://example.com"), "example.com");
    }

    #[test]
    fn make_result_omits_display_url_for_empty_url() {
        let now = "2026-01-01T00:00:00.000Z";
        let r = make_result("x", Item::default(), 0, now);
        assert!(r.get("display_url").is_none());
        assert_eq!(r["url"], json!(""));
        assert_eq!(r["position"], json!(1));
        assert!(r["score"].is_null());
        assert!(r["content"].is_null());
        assert_eq!(r["citation"]["provider"], json!("x"));
    }

    #[test]
    fn score_is_clamped() {
        let now = "2026-01-01T00:00:00.000Z";
        let hi = make_result(
            "x",
            Item {
                score: Some(2.0),
                ..Item::default()
            },
            0,
            now,
        );
        assert_eq!(hi["score"], json!(1.0));
        let lo = make_result(
            "x",
            Item {
                score: Some(-1.0),
                ..Item::default()
            },
            0,
            now,
        );
        assert_eq!(lo["score"], json!(0.0));
    }

    #[test]
    fn serper_news_uses_the_news_array() {
        let data = json!({"news": [{"title": "N", "link": "https://a/b", "date": "d"}],
                          "organic": [{"title": "O", "link": "https://c/d"}],
                          "searchParameters": {"totalResults": 7}});
        let news = normalize("serper", &data, "news");
        assert_eq!(news.results.len(), 1);
        assert_eq!(news.results[0]["title"], json!("N"));
        assert_eq!(news.total_results, json!(7));
        let web = normalize("serper", &data, "web");
        assert_eq!(web.results[0]["title"], json!("O"));
    }

    /// `item.snippet || item.description || ""` (`normalizers.js:157`) — an empty
    /// string must fall through, which `Option::or_else` alone does not do.
    #[test]
    fn falsy_fields_fall_through_like_js_or() {
        let data = json!({"organic_results": [
            {"title": "T", "link": "https://a/b", "snippet": "", "description": "D",
             "date": null, "published_at": "2026-01-02"},
        ]});
        let n = normalize("searchapi", &data, "web");
        assert_eq!(n.results[0]["snippet"], json!("D"));
        assert_eq!(n.results[0]["published_at"], json!("2026-01-02"));

        // `item.link || item.url` and `publish_date || published_at`.
        let glm = json!({"results": [{"title": "G", "link": "", "url": "https://c/d",
                                      "content": "c", "publish_date": "",
                                      "published_at": "2026-01-03"}]});
        let n = normalize("glm", &glm, "web");
        assert_eq!(n.results[0]["url"], json!("https://c/d"));
        assert_eq!(n.results[0]["published_at"], json!("2026-01-03"));

        // `content.length` is JS `.length` — UTF-16 units.
        let with_text = json!({"results": [{"title": "E", "url": "https://e/f",
                                            "text": "😀", "highlights": []}]});
        let n = normalize("exa", &with_text, "web");
        assert_eq!(n.results[0]["content"]["length"], json!(2));
        // `highlights?.[0] || text?.slice(0, 300)` — the empty array does not win.
        assert_eq!(n.results[0]["snippet"], json!("😀"));
    }

    #[test]
    fn glm_unwraps_the_mcp_text_envelope() {
        let inner = json!({"results": [{"title": "T", "link": "https://x/y", "content": "c"}]});
        let data = json!({"result": {"content": [{"type": "text", "text": inner.to_string()}]}});
        let n = normalize("glm", &data, "web");
        assert_eq!(n.results.len(), 1);
        assert_eq!(n.results[0]["url"], json!("https://x/y"));
    }

    #[test]
    fn xquik_builds_the_tweet_url_and_pagination() {
        let data = json!({
            "tweets": [{"id": "123", "text": "hi", "createdAt": "2026-01-01T00:00:00Z",
                        "author": {"username": "u", "name": "U"},
                        "media": [{"mediaUrl": "https://img"}]}],
            "has_next_page": true,
            "next_cursor": "abc"
        });
        let n = normalize("xquik", &data, "web");
        assert_eq!(n.results[0]["url"], json!("https://x.com/u/status/123"));
        assert_eq!(n.results[0]["title"], json!("@u on X"));
        assert_eq!(n.results[0]["metadata"]["image_url"], json!("https://img"));
        assert_eq!(n.results[0]["metadata"]["source_type"], json!("x_post"));
        let page = n.pagination.unwrap();
        assert_eq!(page["has_more"], json!(true));
        assert_eq!(page["next_cursor"], json!("abc"));
    }

    #[test]
    fn youcom_news_section_and_livecrawl_format() {
        let data = json!({"results": {"news": [
            {"title": "A", "url": "https://a", "snippets": ["snip"], "markdown": "# md"}
        ], "web": [{"title": "W", "url": "https://w"}]}});
        let n = normalize("youcom", &data, "news");
        assert_eq!(n.results.len(), 1);
        assert_eq!(n.results[0]["snippet"], json!("snip"));
        assert_eq!(n.results[0]["content"]["format"], json!("markdown"));
        assert_eq!(n.results[0]["metadata"]["source_type"], json!("news"));
    }

    #[test]
    fn google_pse_total_is_numeric_string_or_null() {
        let data = json!({"items": [], "searchInformation": {"totalResults": "1234"}});
        assert_eq!(
            normalize("google-pse", &data, "web").total_results,
            json!(1234.0)
        );
        let none = json!({"items": []});
        assert_eq!(
            normalize("google-pse", &none, "web").total_results,
            Value::Null
        );
    }

    #[test]
    fn unknown_provider_is_empty() {
        let n = normalize("nope", &json!({"results": [{"title": "x"}]}), "web");
        assert!(n.results.is_empty());
        assert_eq!(n.total_results, Value::Null);
    }
}
