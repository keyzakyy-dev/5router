//! Chat-search wrappers — port of
//! `open-sse/handlers/search/chatSearch.js`.
//!
//! Providers whose registry entry has `searchViaChat` but no `searchConfig`
//! answer `/v1/search` through their chat endpoint with a grounding/search tool
//! turned on. Each config is `(require_credentials, build_body, extract_answer,
//! auth)`; the transport and envelope live in [`super`].

use serde_json::{json, Map, Value};

use super::Citation;

/// How the token rides on the request.
pub(super) enum Auth {
    /// `x-goog-api-key` — Gemini puts the key in a header, not a bearer.
    GoogleKey,
    Bearer,
}

/// One provider's chat-search adapter.
pub(super) struct ChatConfig {
    pub require_credentials: fn(Option<&Value>) -> Option<String>,
    pub build_body: fn(&str, &str, Option<&Value>) -> Value,
    pub extract_answer: fn(&Value) -> Extracted,
    pub auth: Auth,
}

/// What `extractAnswer` hands back.
pub(super) struct Extracted {
    pub text: String,
    pub citations: Vec<Citation>,
    pub tokens: u64,
}

fn none(_: Option<&Value>) -> Option<String> {
    None
}

/// `CHAT_SEARCH_CONFIG[provider]`.
pub(super) fn config(provider_id: &str) -> Option<ChatConfig> {
    Some(match provider_id {
        "gemini" => ChatConfig {
            require_credentials: none,
            build_body: gemini_body,
            extract_answer: gemini_answer,
            auth: Auth::GoogleKey,
        },
        "antigravity" => ChatConfig {
            require_credentials: |creds| {
                let has_project = creds
                    .and_then(|c| c.get("projectId"))
                    .map(db_repos::js_truthy)
                    .unwrap_or(false);
                (!has_project).then(|| {
                    "Antigravity account has no projectId — reconnect the account".to_string()
                })
            },
            build_body: antigravity_body,
            extract_answer: antigravity_answer,
            auth: Auth::Bearer,
        },
        "openai" => ChatConfig {
            require_credentials: none,
            build_body: openai_body,
            extract_answer: openai_answer,
            auth: Auth::Bearer,
        },
        "xai" => ChatConfig {
            require_credentials: none,
            build_body: responses_body,
            extract_answer: responses_answer,
            auth: Auth::Bearer,
        },
        "kimi" => ChatConfig {
            require_credentials: none,
            build_body: kimi_body,
            extract_answer: kimi_answer,
            auth: Auth::Bearer,
        },
        "minimax" => ChatConfig {
            require_credentials: none,
            build_body: minimax_body,
            extract_answer: minimax_answer,
            auth: Auth::Bearer,
        },
        "perplexity" => ChatConfig {
            require_credentials: none,
            build_body: perplexity_body,
            extract_answer: perplexity_answer,
            auth: Auth::Bearer,
        },
        "perplexity-agent" => ChatConfig {
            require_credentials: none,
            build_body: perplexity_agent_body,
            extract_answer: perplexity_agent_answer,
            auth: Auth::Bearer,
        },
        _ => return None,
    })
}

/// `toResult` (`chatSearch.js:24`) — the chat lane's own result shape, which
/// differs from the normalizers': `content` here is a bare string and
/// `metadata` is empty.
pub(super) fn to_result(provider_id: &str, c: &Citation, idx: usize, retrieved_at: &str) -> Value {
    let mut out = Map::new();
    out.insert("title".into(), json!(c.title));
    out.insert("url".into(), json!(c.url));
    out.insert("snippet".into(), json!(c.snippet));
    out.insert("position".into(), json!(idx + 1));
    out.insert("score".into(), Value::Null);
    out.insert("published_at".into(), Value::Null);
    out.insert("favicon_url".into(), Value::Null);
    out.insert(
        "content".into(),
        c.content.clone().map(Value::String).unwrap_or(Value::Null),
    );
    out.insert("metadata".into(), json!({}));
    out.insert(
        "citation".into(),
        json!({ "provider": provider_id, "retrieved_at": retrieved_at, "rank": idx + 1 }),
    );
    out.insert("provider_raw".into(), Value::Null);
    Value::Object(out)
}

// ------------------------------------------------------------ request bodies

fn gemini_body(query: &str, _model: &str, _creds: Option<&Value>) -> Value {
    json!({
        "contents": [{ "role": "user", "parts": [{ "text": query }] }],
        "tools": [{ "google_search": {} }],
    })
}

/// `AG_SEARCH_GENERATION_CONFIG`.
const AG_GENERATION_CONFIG: (f64, u64) = (1.0, 8192);

fn antigravity_body(query: &str, model: &str, creds: Option<&Value>) -> Value {
    json!({
        "project": creds.and_then(|c| c.get("projectId")).cloned().unwrap_or(Value::Null),
        "model": model,
        "userAgent": "antigravity",
        "requestType": "search",
        "request": {
            "contents": [{ "role": "user", "parts": [{ "text": query }] }],
            "tools": [{ "googleSearch": {} }],
            "generationConfig": {
                "temperature": AG_GENERATION_CONFIG.0,
                "maxOutputTokens": AG_GENERATION_CONFIG.1,
            },
        },
    })
}

fn openai_body(query: &str, model: &str, _creds: Option<&Value>) -> Value {
    let mut body = json!({
        "model": model,
        "messages": [{ "role": "user", "content": query }],
    });
    // Non-search-preview models need the explicit tool.
    if !model.to_lowercase().contains("search") {
        body["tools"] = json!([{ "type": "web_search" }]);
    }
    body
}

fn responses_body(query: &str, model: &str, _creds: Option<&Value>) -> Value {
    json!({
        "model": model,
        "input": [{ "role": "user", "content": query }],
        "tools": [{ "type": "web_search" }],
    })
}

/// minimax takes the chat shape with a `web_search` tool, not
/// `/v1/responses`.
fn minimax_body(query: &str, model: &str, _creds: Option<&Value>) -> Value {
    json!({
        "model": model,
        "messages": [{ "role": "user", "content": query }],
        "tools": [{ "type": "web_search" }],
    })
}

fn kimi_body(query: &str, model: &str, _creds: Option<&Value>) -> Value {
    json!({
        "model": model,
        "messages": [{ "role": "user", "content": query }],
        "tools": [{ "type": "builtin_function", "function": { "name": "$web_search" } }],
    })
}

fn perplexity_body(query: &str, model: &str, _creds: Option<&Value>) -> Value {
    json!({
        "model": model,
        "messages": [{ "role": "user", "content": query }],
    })
}

fn perplexity_agent_body(query: &str, model: &str, _creds: Option<&Value>) -> Value {
    json!({
        "model": model,
        "input": query,
        "tools": [{ "type": "web_search" }],
    })
}

// ---------------------------------------------------------------- extraction

fn text_of(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or("").to_string()
}

fn total_tokens(data: &Value) -> u64 {
    data.pointer("/usage/total_tokens")
        .or_else(|| data.pointer("/usage/totalTokenCount"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// `normalizeCitation(c)` — a bare URL string or an object with `url`.
fn normalize_citation(c: &Value) -> Option<Citation> {
    match c {
        Value::String(s) if !s.is_empty() => Some(Citation {
            url: s.clone(),
            ..Citation::default()
        }),
        Value::Object(_) => {
            let url = c
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            Some(Citation {
                url: url.to_string(),
                title: text_of(c.get("title")),
                snippet: text_of(c.get("snippet")),
                content: c.get("content").and_then(Value::as_str).map(str::to_string),
            })
        }
        _ => None,
    }
}

fn gemini_answer(data: &Value) -> Extracted {
    let candidate = data.pointer("/candidates/0");
    let text = candidate
        .and_then(|c| c.pointer("/content/parts"))
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text"))
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    let citations = candidate
        .and_then(|c| c.pointer("/groundingMetadata/groundingChunks"))
        .and_then(Value::as_array)
        .map(|chunks| {
            chunks
                .iter()
                .filter_map(|ch| ch.get("web"))
                .map(|w| Citation {
                    url: text_of(w.get("uri").or_else(|| w.get("url"))),
                    title: text_of(w.get("title")),
                    ..Citation::default()
                })
                .filter(|c| !c.url.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Extracted {
        text,
        citations,
        tokens: data
            .pointer("/usageMetadata/totalTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    }
}

/// `expandSegment` (`chatSearch.js:47`) — widen a grounded segment to the
/// surrounding sentence(s), trimming the partial words the window cut.
fn expand_segment(text: &str, segment: &Value) -> String {
    // `Number.isInteger(x)` — 4 and 4.0 are both integers in JS.
    let int = |v: Option<&Value>| {
        v.and_then(Value::as_f64)
            .filter(|f| f.fract() == 0.0)
            .map(|f| f as i64)
    };
    let (Some(start_index), Some(end_index)) =
        (int(segment.get("startIndex")), int(segment.get("endIndex")))
    else {
        return String::new();
    };
    if text.is_empty() {
        return String::new();
    }
    // JS `slice`/`length` are UTF-16 units, not chars or bytes.
    let len = utils_core::utf16::len(text) as i64;
    let start = (start_index - 150).max(0);
    let end = (end_index + 250).min(len);
    if start >= end {
        return String::new();
    }
    let from = utils_core::utf16::unit_to_byte(text, start as usize);
    let to = utils_core::utf16::unit_to_byte(text, end as usize);
    let mut out = text[from..to].trim().to_string();
    if start > 0 {
        out = format!("...{}", drop_leading_word(&out));
    }
    if end < len {
        out = format!("{}...", drop_trailing_word(&out));
    }
    out.trim().to_string()
}

/// `/^\S+/` removal.
fn drop_leading_word(s: &str) -> String {
    match s.char_indices().find(|(_, c)| c.is_whitespace()) {
        Some((idx, _)) => s[idx..].to_string(),
        None => String::new(),
    }
}

/// `/\S+$/` removal.
fn drop_trailing_word(s: &str) -> String {
    match s.char_indices().rev().find(|(_, c)| c.is_whitespace()) {
        Some((idx, c)) => s[..idx + c.len_utf8()].to_string(),
        None => String::new(),
    }
}

/// Insertion-ordered dedupe (`new Set()`).
fn push_unique(list: &mut Vec<String>, value: &str) {
    if !value.is_empty() && !list.iter().any(|v| v == value) {
        list.push(value.to_string());
    }
}

fn join_pieces(pieces: &[String], sep: &str) -> String {
    pieces
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(sep)
        .trim()
        .to_string()
}

struct AgSource {
    title: String,
    snippets: Vec<String>,
    contexts: Vec<String>,
}

fn antigravity_answer(data: &Value) -> Extracted {
    // The payload is wrapped in `{ response: {...} }`.
    let response = data.get("response").unwrap_or(data);
    let candidate = response.pointer("/candidates/0");
    let text = candidate
        .and_then(|c| c.pointer("/content/parts"))
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text"))
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    let chunks = candidate
        .and_then(|c| c.pointer("/groundingMetadata/groundingChunks"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let supports = candidate
        .and_then(|c| c.pointer("/groundingMetadata/groundingSupports"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    // One source per URL, in first-seen order.
    let mut sources: Vec<(String, AgSource)> = Vec::new();
    let mut by_index: Vec<Option<usize>> = Vec::with_capacity(chunks.len());
    for ch in &chunks {
        let Some(web) = ch.get("web") else {
            by_index.push(None);
            continue;
        };
        let url = text_of(web.get("uri").or_else(|| web.get("url")));
        if url.is_empty() {
            by_index.push(None);
            continue;
        }
        let pos = match sources.iter().position(|(u, _)| *u == url) {
            Some(p) => p,
            None => {
                sources.push((
                    url.clone(),
                    AgSource {
                        title: text_of(web.get("title")),
                        snippets: Vec::new(),
                        contexts: Vec::new(),
                    },
                ));
                sources.len() - 1
            }
        };
        by_index.push(Some(pos));
    }

    for support in &supports {
        let segment = support.get("segment");
        let grounded = segment
            .and_then(|s| s.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let expanded = segment
            .map(|s| expand_segment(&text, s))
            .unwrap_or_default();
        let expanded = if expanded.is_empty() {
            grounded.to_string()
        } else {
            expanded
        };
        let Some(indices) = support
            .get("groundingChunkIndices")
            .and_then(Value::as_array)
        else {
            continue;
        };
        for idx in indices {
            let Some(pos) = idx
                .as_u64()
                .map(|i| i as usize)
                .and_then(|i| by_index.get(i).copied().flatten())
            else {
                continue;
            };
            let source = &mut sources[pos].1;
            if !grounded.is_empty() {
                push_unique(&mut source.snippets, grounded);
            }
            if !expanded.is_empty() {
                push_unique(&mut source.contexts, &expanded);
            }
        }
    }

    let citations = sources
        .into_iter()
        .map(|(url, source)| {
            let snippet = {
                let joined = join_pieces(&source.snippets, " | ");
                if joined.is_empty() {
                    source.title.clone()
                } else {
                    joined
                }
            };
            let content = {
                let joined = join_pieces(&source.contexts, "\n\n");
                if joined.is_empty() {
                    snippet.clone()
                } else {
                    joined
                }
            };
            Citation {
                url,
                title: source.title,
                snippet,
                content: Some(content),
            }
        })
        .collect();

    Extracted {
        text,
        citations,
        tokens: response
            .pointer("/usageMetadata/totalTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    }
}

fn openai_answer(data: &Value) -> Extracted {
    let message = data.pointer("/choices/0/message");
    let text = text_of(message.and_then(|m| m.get("content")));
    let from_ann: Vec<Citation> = message
        .and_then(|m| m.get("annotations"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|a| a.get("url_citation"))
                .map(|u| Citation {
                    url: text_of(u.get("url")),
                    title: text_of(u.get("title")),
                    ..Citation::default()
                })
                .filter(|c| !c.url.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let from_top: Vec<Citation> = data
        .get("citations")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(normalize_citation).collect())
        .unwrap_or_default();
    let citations = if from_ann.is_empty() {
        from_top
    } else {
        from_ann
    };
    Extracted {
        text,
        citations,
        tokens: total_tokens(data),
    }
}

/// The `/v1/responses` shape: `output[]` blocks carrying text and annotations,
/// plus an optional top-level `citations` fallback.
fn responses_answer(data: &Value) -> Extracted {
    let mut text = String::new();
    let mut citations = Vec::new();
    if let Some(output) = data.get("output").and_then(Value::as_array) {
        for item in output {
            let Some(parts) = item.get("content").and_then(Value::as_array) else {
                continue;
            };
            for part in parts {
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
                let Some(anns) = part.get("annotations").and_then(Value::as_array) else {
                    continue;
                };
                for a in anns {
                    // `a?.url ? a : a?.url_citation`
                    let candidate = if a.get("url").map(db_repos::js_truthy).unwrap_or(false) {
                        Some(a.clone())
                    } else {
                        a.get("url_citation").cloned()
                    };
                    if let Some(c) = candidate.as_ref().and_then(normalize_citation) {
                        citations.push(c);
                    }
                }
            }
        }
    }
    if citations.is_empty() {
        if let Some(list) = data.get("citations").and_then(Value::as_array) {
            citations.extend(list.iter().filter_map(normalize_citation));
        }
    }
    Extracted {
        text,
        citations,
        tokens: total_tokens(data),
    }
}

/// perplexity-agent is `/v1/responses`-shaped but its `output[]` items also
/// carry a `results[]` list of citations.
fn perplexity_agent_answer(data: &Value) -> Extracted {
    let mut out = responses_answer(data);
    if let Some(output) = data.get("output").and_then(Value::as_array) {
        for item in output {
            let Some(results) = item.get("results").and_then(Value::as_array) else {
                continue;
            };
            for r in results {
                let url = r
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        r.get("link")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    });
                let Some(url) = url else { continue };
                out.citations.push(Citation {
                    url: url.to_string(),
                    title: text_of(r.get("title")),
                    snippet: text_of(r.get("snippet")),
                    content: None,
                });
            }
        }
    }
    out
}

/// The `search_results|results|references` items inside a `function.arguments`
/// JSON string.
fn tool_call_items(message: Option<&Value>, keys: &[&str]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let Some(calls) = message
        .and_then(|m| m.get("tool_calls"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for call in calls {
        let Some(arg_str) = call.pointer("/function/arguments") else {
            continue;
        };
        let parsed: Value = match arg_str {
            Value::String(s) => match serde_json::from_str(s) {
                Ok(v) => v,
                Err(_) => continue,
            },
            other => other.clone(),
        };
        let items = keys
            .iter()
            .find_map(|k| parsed.get(*k).and_then(Value::as_array))
            .cloned()
            .unwrap_or_default();
        for it in &items {
            let Some(url) = it
                .get("url")
                .or_else(|| it.get("link"))
                .and_then(Value::as_str)
                .filter(|u| !u.is_empty())
            else {
                continue;
            };
            out.push((
                url.to_string(),
                text_of(it.get("title")),
                text_of(it.get("snippet").or_else(|| it.get("summary"))),
            ));
        }
    }
    out
}

fn kimi_answer(data: &Value) -> Extracted {
    let message = data.pointer("/choices/0/message");
    let text = text_of(message.and_then(|m| m.get("content")));
    let citations = tool_call_items(message, &["search_results", "results", "references"])
        .into_iter()
        .map(|(url, title, snippet)| Citation {
            url,
            title,
            snippet,
            content: None,
        })
        .collect();
    Extracted {
        text,
        citations,
        tokens: total_tokens(data),
    }
}

fn minimax_answer(data: &Value) -> Extracted {
    let message = data.pointer("/choices/0/message");
    let text = text_of(message.and_then(|m| m.get("content")));
    let mut citations: Vec<Citation> = data
        .get("web_search_results")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|it| {
                    let url = it
                        .get("url")
                        .or_else(|| it.get("link"))
                        .and_then(Value::as_str)
                        .filter(|u| !u.is_empty())?;
                    Some(Citation {
                        url: url.to_string(),
                        title: text_of(it.get("title")),
                        snippet: text_of(it.get("snippet").or_else(|| it.get("summary"))),
                        content: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if citations.is_empty() {
        citations = tool_call_items(message, &["results", "search_results"])
            .into_iter()
            .map(|(url, title, snippet)| Citation {
                url,
                title,
                snippet,
                content: None,
            })
            .collect();
    }
    Extracted {
        text,
        citations,
        tokens: total_tokens(data),
    }
}

fn perplexity_answer(data: &Value) -> Extracted {
    let text = text_of(data.pointer("/choices/0/message/content"));
    let citations = data
        .get("citations")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(normalize_citation).collect())
        .unwrap_or_default();
    Extracted {
        text,
        citations,
        tokens: total_tokens(data),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_search_via_chat_provider_has_a_config() {
        for id in provider_registry::ids() {
            let Some(cfg) = provider_registry::provider_config(id) else {
                continue;
            };
            let via = cfg.get("searchViaChat").filter(|v| !v.is_null());
            if via.is_none() {
                continue;
            }
            // A `searchViaChat` entry with no endpoint is answered through
            // `searchConfig` or not at all; only endpoint-bearing ones reach here.
            let has_endpoint = via
                .and_then(|v| v.get("endpoint"))
                .and_then(Value::as_str)
                .is_some_and(|e| !e.is_empty());
            if has_endpoint {
                assert!(
                    config(id).is_some(),
                    "{id} has searchViaChat.endpoint but no adapter"
                );
            }
        }
    }

    #[test]
    fn openai_adds_the_tool_only_for_non_search_models() {
        let body = openai_body("q", "gpt-4o-mini", None);
        assert!(body.get("tools").is_some());
        let search = openai_body("q", "gpt-4o-search-preview", None);
        assert!(search.get("tools").is_none());
    }

    #[test]
    fn gemini_extracts_text_and_grounding() {
        let data = json!({
            "candidates": [{
                "content": { "parts": [{ "text": "hi " }, { "text": "there" }] },
                "groundingMetadata": { "groundingChunks": [
                    { "web": { "uri": "https://a", "title": "A" } },
                    { "web": { "url": "https://b" } }
                ]}
            }],
            "usageMetadata": { "totalTokenCount": 42 }
        });
        let out = gemini_answer(&data);
        assert_eq!(out.text, "hi there");
        assert_eq!(out.citations.len(), 2);
        assert_eq!(out.citations[1].url, "https://b");
        assert_eq!(out.tokens, 42);
    }

    #[test]
    fn antigravity_dedupes_sources_and_builds_snippets() {
        let data = json!({
            "response": {
                "candidates": [{
                    "content": { "parts": [{ "text": "Alpha beta gamma." }] },
                    "groundingMetadata": {
                        "groundingChunks": [
                            { "web": { "uri": "https://a", "title": "A" } },
                            { "web": { "uri": "https://a", "title": "A" } }
                        ],
                        "groundingSupports": [{
                            "segment": { "startIndex": 0, "endIndex": 5, "text": "Alpha" },
                            "groundingChunkIndices": [0, 1]
                        }]
                    }
                }],
                "usageMetadata": { "totalTokenCount": 7 }
            }
        });
        let out = antigravity_answer(&data);
        assert_eq!(out.citations.len(), 1, "one source per URL");
        assert_eq!(out.citations[0].snippet, "Alpha");
        assert!(out.citations[0]
            .content
            .as_deref()
            .unwrap()
            .contains("Alpha"));
        assert_eq!(out.tokens, 7);
    }

    #[test]
    fn antigravity_requires_a_project_id() {
        let cfg = config("antigravity").unwrap();
        assert!((cfg.require_credentials)(Some(&json!({}))).is_some());
        assert!((cfg.require_credentials)(Some(&json!({"projectId": "p"}))).is_none());
    }

    #[test]
    fn kimi_reads_tool_call_arguments() {
        let data = json!({
            "choices": [{ "message": {
                "content": "answer",
                "tool_calls": [{ "function": { "arguments": "{\"search_results\":[{\"url\":\"https://a\",\"title\":\"A\"}]}" } }]
            }}]
        });
        let out = kimi_answer(&data);
        assert_eq!(out.text, "answer");
        assert_eq!(out.citations.len(), 1);
        assert_eq!(out.citations[0].url, "https://a");
    }

    #[test]
    fn perplexity_string_citations_become_results() {
        let data = json!({
            "choices": [{ "message": { "content": "x" } }],
            "citations": ["https://a", { "url": "https://b", "title": "B" }]
        });
        let out = perplexity_answer(&data);
        assert_eq!(out.citations.len(), 2);
        assert_eq!(out.citations[0].url, "https://a");
        assert_eq!(out.citations[1].title, "B");
    }

    #[test]
    fn to_result_keeps_content_as_a_bare_string() {
        let c = Citation {
            url: "https://a".into(),
            title: "A".into(),
            snippet: "s".into(),
            content: Some("ctx".into()),
        };
        let r = to_result("antigravity", &c, 0, "2026-01-01T00:00:00.000Z");
        assert_eq!(r["content"], json!("ctx"));
        assert_eq!(r["citation"]["rank"], json!(1));
        assert_eq!(r["metadata"], json!({}));
        assert!(r["score"].is_null());
    }

    #[test]
    fn expand_segment_trims_partial_words() {
        // MARKER-X
        // The 150/250 window swallows a short answer whole.
        let text = "The quick brown fox";
        let out = expand_segment(text, &json!({"startIndex": 4, "endIndex": 9}));
        assert_eq!(out, "The quick brown fox");

        // Far enough in, both edges cut a word and both get an ellipsis.
        let long = "word ".repeat(200);
        let out = expand_segment(&long, &json!({"startIndex": 400, "endIndex": 410}));
        assert!(out.starts_with("..."), "{out}");
        assert!(out.ends_with("..."), "{out}");
    }

    /// `startIndex`/`endIndex` and `text.length` are UTF-16 units in JS
    /// (`chatSearch.js:47`), so an astral char must not shrink the window.
    #[test]
    fn expand_segment_window_is_measured_in_utf16_units() {
        let text = "😀 ".repeat(200); // 600 units, 400 chars
        let out = expand_segment(&text, &json!({"startIndex": 500, "endIndex": 500}));
        // Units 350..600 survive; counted in chars the same window is only 50.
        assert!(out.chars().count() >= 160, "{}", out.chars().count());

        // `!Number.isInteger(x)` rejects 4.5, which would truncate silently.
        assert_eq!(
            expand_segment(&text, &json!({"startIndex": 4.5, "endIndex": 8})),
            ""
        );
    }
}
