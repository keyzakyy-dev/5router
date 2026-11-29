//! The non-chat `/v1/*` endpoints (ADR-133): `/v1/embeddings`,
//! `/v1/images/generations`, `/v1/audio/speech`, `/v1/audio/transcriptions`,
//! `/v1/audio/voices`, `/v1/search`, `/v1/web/fetch`, `/v1beta/models`, and the
//! Ollama-compatible `/v1/api/chat` alias.
//!
//! Each shares the chat path's contract: API-key enforcement, per-key access
//! control, credential selection with the multi-account fallback loop, and a
//! JSON error body in `errorResponse`'s shape.
//!
//! # Security notes
//!
//! * The API key gate is the same one the chat route uses — these endpoints are
//!   on the guard's public-LLM prefix list, so this is the only authentication
//!   they get.
//! * Credentials come from [`get_provider_credentials`], never from the request;
//!   nothing from the connection is echoed in a response or an error.
//! * `/v1/web/fetch` performs an outbound fetch of a caller-supplied URL: remote
//!   callers are SSRF-filtered before the request is made.

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{OriginalUri, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::chat::accounts::{get_provider_credentials, Selection};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/embeddings", post(embeddings).options(cors))
        .route(
            "/v1/images/generations",
            post(image_generation).options(cors),
        )
        .route("/v1/audio/speech", post(super::tts::tts).options(cors))
        .route(
            "/v1/audio/transcriptions",
            post(super::stt::transcriptions).options(cors),
        )
        .route("/v1/audio/voices", get(voices).options(cors_voices))
        .route("/v1/search", post(super::search::search).options(cors))
        .route(
            "/v1/web/fetch",
            post(super::fetch_route::web_fetch).options(cors),
        )
        .route("/v1beta/models", get(gemini_models).options(cors_get))
        .route("/api/v1beta/models", get(gemini_models).options(cors_get))
        .route("/v1/api/chat", post(ollama_chat).options(cors))
        // Next rewrites `/api/v1/*` and `/v1/v1/*` to these same media lanes.
        .route("/api/v1/embeddings", post(embeddings).options(cors))
        .route(
            "/api/v1/images/generations",
            post(image_generation).options(cors),
        )
        .route("/api/v1/audio/speech", post(super::tts::tts).options(cors))
        .route(
            "/api/v1/audio/transcriptions",
            post(super::stt::transcriptions).options(cors),
        )
        .route("/api/v1/audio/voices", get(voices).options(cors_voices))
        .route("/api/v1/search", post(super::search::search).options(cors))
        .route(
            "/api/v1/web/fetch",
            post(super::fetch_route::web_fetch).options(cors),
        )
        .route("/api/v1/api/chat", post(ollama_chat).options(cors))
        .route("/v1/v1/embeddings", post(embeddings).options(cors))
        .route(
            "/v1/v1/images/generations",
            post(image_generation).options(cors),
        )
        .route("/v1/v1/audio/speech", post(super::tts::tts).options(cors))
        .route(
            "/v1/v1/audio/transcriptions",
            post(super::stt::transcriptions).options(cors),
        )
        .route("/v1/v1/audio/voices", get(voices).options(cors_voices))
        .route("/v1/v1/search", post(super::search::search).options(cors))
        .route(
            "/v1/v1/web/fetch",
            post(super::fetch_route::web_fetch).options(cors),
        )
        .route("/v1/v1/api/chat", post(ollama_chat).options(cors))
}

const CORS: &[(&str, &str)] = &[("Access-Control-Allow-Origin", "*")];

/// `OPTIONS` for the read-only Gemini list: 200, `null` body, `GET, OPTIONS`
/// (route.js:6-14).
async fn cors_get() -> Response {
    let mut res = Json(Value::Null).into_response();
    for (k, v) in [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, OPTIONS"),
        (header::ACCESS_CONTROL_ALLOW_HEADERS, "*"),
    ] {
        res.headers_mut().insert(k, v.parse().unwrap());
    }
    res
}

/// `OPTIONS /v1/audio/voices`: `GET, OPTIONS`, no Allow-Headers
/// (`route.js:14-18`).
async fn cors_voices() -> Response {
    let mut res = axum::http::StatusCode::NO_CONTENT.into_response();
    for (k, v) in [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, OPTIONS"),
    ] {
        res.headers_mut().insert(k, v.parse().unwrap());
    }
    res
}

/// `OPTIONS` for the read-only Gemini list is handled by [`cors_get`]; every
/// other POST lane answers `200` + `POST, OPTIONS` + `Allow-Headers: *`
/// (`src/app/api/v1/search/route.js:6-14` and its five siblings — the shape
/// `/v1/api/chat` also uses, `.../api/chat/route.js:12-20`).
async fn cors() -> Response {
    let mut res = Json(Value::Null).into_response();
    for (k, v) in [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ACCESS_CONTROL_ALLOW_METHODS, "POST, OPTIONS"),
        (header::ACCESS_CONTROL_ALLOW_HEADERS, "*"),
    ] {
        res.headers_mut().insert(k, v.parse().unwrap());
    }
    res
}

fn with_cors(mut res: Response) -> Response {
    for (k, v) in CORS {
        res.headers_mut().insert(
            axum::http::HeaderName::try_from(*k).unwrap(),
            v.parse().unwrap(),
        );
    }
    res
}

pub(crate) fn error_info(status: u16) -> (&'static str, &'static str) {
    match status {
        400 => ("invalid_request_error", "bad_request"),
        401 => ("authentication_error", "invalid_api_key"),
        402 => ("billing_error", "payment_required"),
        403 => ("permission_error", "insufficient_quota"),
        404 => ("invalid_request_error", "model_not_found"),
        406 => ("invalid_request_error", "model_not_supported"),
        429 => ("rate_limit_error", "rate_limit_exceeded"),
        500 => ("server_error", "internal_server_error"),
        502 => ("server_error", "bad_gateway"),
        503 => ("server_error", "service_unavailable"),
        504 => ("server_error", "gateway_timeout"),
        s if s >= 500 => ("server_error", "internal_server_error"),
        _ => ("invalid_request_error", ""),
    }
}

pub(crate) fn error_response(status: StatusCode, message: &str) -> Response {
    let (err_type, err_code) = error_info(status.as_u16());
    with_cors(
        (
            status,
            Json(json!({
                "error": {
                    "message": message,
                    "type": err_type,
                    "code": err_code,
                }
            })),
        )
            .into_response(),
    )
}

fn missing_key() -> Response {
    error_response(StatusCode::UNAUTHORIZED, "Missing API key")
}

/// `extractApiKey(request)` — `Authorization: Bearer`, else `x-api-key`.
fn api_key(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = value.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
        {
            let key = rest.trim();
            if !key.is_empty() {
                return Some(key.to_string());
            }
        }
    }
    headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `requireApiKey` enforcement, when the setting is on. A missing or unknown key
/// is a 401 before any upstream call is made.
pub(crate) fn enforce_api_key(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(json!({}));
    if settings
        .get("requireApiKey")
        .map(db_repos::js_truthy)
        .unwrap_or(false)
    {
        let Some(key) = api_key(headers) else {
            return Some(missing_key());
        };
        let known = db_repos::api_keys::get_api_keys(&state.db)
            .map(|list| {
                list.iter().any(|k| {
                    k.get("key").and_then(Value::as_str) == Some(key.as_str())
                        && k.get("isActive").map(db_repos::js_truthy).unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if !known {
            return Some(error_response(StatusCode::UNAUTHORIZED, "Invalid API key"));
        }
    }
    None
}

/// `getModelInfo(modelStr)` — `(provider, model)`.
/// Per-key access control, checked before any credential lookup. `None` when
/// the key is unrestricted or the target is on its allow list.
pub(crate) fn access_ctx<'a>(
    state: &'a AppState,
    headers: &HeaderMap,
) -> Option<crate::key_access::KeyAccessContext<'a>> {
    crate::key_access::context(state, headers, None)
}

pub(crate) fn enforce_resolved_key(
    ctx: Option<&crate::key_access::KeyAccessContext<'_>>,
    requested: &str,
    provider: &str,
    model: &str,
) -> Option<Response> {
    crate::key_access::enforce_resolved(ctx, requested, Some(provider), Some(model))
}

pub(crate) fn model_info(state: &AppState, model_str: &str) -> (String, String) {
    // `getModelInfo` — provider nodes (`openai-compatible-*`, `custom-embedding-*`)
    // resolve by prefix; a combo yields no provider (invalid here).
    let (provider, model) = crate::chat::model::ModelResolver::new(&state.db).model_info(model_str);
    (provider.unwrap_or_default(), model)
}

/// `exactEmbeddingUsage(raw)` — the source's deliberately narrow rule: prompt
/// only, integer, positive, zero completion, matching total. An estimate is
/// rejected outright, so a provider that guesses never becomes billed usage.
fn exact_embedding_usage(raw: &Value) -> Option<Value> {
    if !raw.is_object() || raw.get("estimated") == Some(&Value::Bool(true)) {
        return None;
    }
    let prompt = raw
        .get("prompt_tokens")
        .or_else(|| raw.get("input_tokens"))
        .and_then(Value::as_i64);
    let completion = raw
        .get("completion_tokens")
        .or_else(|| raw.get("output_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let total = raw.get("total_tokens").and_then(Value::as_i64);
    let prompt = prompt.filter(|p| *p > 0)?;
    if completion != 0 || total != Some(prompt) {
        return None;
    }
    Some(json!({
        "prompt_tokens": prompt,
        "completion_tokens": 0,
        "total_tokens": prompt,
    }))
}

fn base_url_for(provider: &str, media_key: &str) -> Option<String> {
    provider_registry::media_config(provider)
        .and_then(|m| m.get(media_key).cloned())
        .and_then(|c| c.get("baseUrl").and_then(Value::as_str).map(String::from))
        .or_else(|| provider_registry::base_url(provider))
}

// ---------------------------------------------------------------- embeddings

/// `OPENAI_COMPAT_PROVIDERS` — the registry-id list whose adapter is the plain
/// OpenAI one (URL/headers/body all derived from the registry entry).
const OPENAI_EMBED_PROVIDERS: [&str; 10] = [
    "openai",
    "openrouter",
    "mistral",
    "voyage-ai",
    "fireworks",
    "together",
    "nebius",
    "nvidia",
    "jina-ai",
    "vercel-ai-gateway",
];

/// `getEmbeddingAdapter(provider)` — the adapter family, `None` for a provider
/// that does not serve embeddings (the source answers 400 for that).
#[derive(Clone, Copy, PartialEq)]
enum EmbedKind {
    OpenAi,
    Gemini,
    Github,
    CompatNode,
    SelfHosted,
    OllamaLocal,
}

fn embedding_adapter(provider: &str) -> Option<EmbedKind> {
    if OPENAI_EMBED_PROVIDERS.contains(&provider) {
        return Some(EmbedKind::OpenAi);
    }
    match provider {
        "gemini" | "google_ai_studio" => Some(EmbedKind::Gemini),
        "github" => Some(EmbedKind::Github),
        "selfhosted-embedding" => Some(EmbedKind::SelfHosted),
        "ollama-local" => Some(EmbedKind::OllamaLocal),
        _ if provider.starts_with("openai-compatible-")
            || provider.starts_with("custom-embedding-") =>
        {
            Some(EmbedKind::CompatNode)
        }
        _ => None,
    }
}

/// `encodeURIComponent` for the Gemini `?key=`.
const URI_COMPONENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

const GEMINI_EMBED_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";
const COMPAT_DEFAULT_BASE: &str = "https://api.openai.com/v1";
const OLLAMA_DEFAULT_HOST: &str = "http://localhost:11434";

const SELFHOSTED_MISSING_BASE_URL: &str = "Self-hosted Embedding needs an endpoint: set this connection's baseUrl to the OpenAI base URL of your server, e.g. http://host:8080/v1 (note the /v1 — \"/embeddings\" is appended to it). Refusing to fall back to api.openai.com, which would send your input and API key to OpenAI.";

fn media_embedding_base(provider: &str) -> Option<String> {
    provider_registry::media_config(provider)?
        .get("embeddingConfig")?
        .get("baseUrl")?
        .as_str()
        .map(String::from)
}

/// One trailing `/`, then one trailing `/embeddings` (both adapters that read a
/// pasted base URL accept either the OpenAI base or a full embeddings URL).
fn strip_embeddings_suffix(raw: &str) -> String {
    raw.trim_end_matches('/')
        .trim_end_matches("/embeddings")
        .to_string()
}

fn embed_secret(creds: &Value) -> String {
    creds
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| creds.get("accessToken").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

/// `creds.copilotToken || creds.providerSpecificData?.copilotToken ||
/// creds.accessToken` — the github embedding adapter sends the short-lived
/// Copilot token, never the long-lived OAuth one, when it has both.
fn copilot_secret(creds: &Value) -> String {
    let non_empty = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    non_empty(creds.get("copilotToken"))
        .or_else(|| non_empty(creds.pointer("/providerSpecificData/copilotToken")))
        .or_else(|| non_empty(creds.get("accessToken")))
        .unwrap_or_default()
}

fn embedding_url(
    kind: EmbedKind,
    provider: &str,
    model: &str,
    input: &Value,
    creds: &Value,
) -> Result<String, String> {
    match kind {
        EmbedKind::OpenAi | EmbedKind::Github => media_embedding_base(provider)
            .or_else(|| (provider == "jina-ai").then(|| "https://api.jina.ai/v1/embeddings".into()))
            .ok_or_else(|| format!("[{provider}/{model}] No embedding endpoint configured")),
        EmbedKind::Gemini => {
            let path = if model.starts_with("models/") {
                model.to_string()
            } else {
                format!("models/{model}")
            };
            let op = if input.is_array() {
                "batchEmbedContents"
            } else {
                "embedContent"
            };
            let secret = embed_secret(creds);
            let key = percent_encoding::utf8_percent_encode(&secret, URI_COMPONENT);
            Ok(format!("{GEMINI_EMBED_BASE}/{path}:{op}?key={key}"))
        }
        EmbedKind::CompatNode => {
            let raw = creds
                .get("providerSpecificData")
                .and_then(|p| p.get("baseUrl"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(COMPAT_DEFAULT_BASE);
            Ok(format!("{}/embeddings", strip_embeddings_suffix(raw)))
        }
        EmbedKind::SelfHosted => {
            let raw = creds
                .get("providerSpecificData")
                .and_then(|p| p.get("baseUrl"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if raw.trim().is_empty() {
                return Err(SELFHOSTED_MISSING_BASE_URL.to_string());
            }
            Ok(format!("{}/embeddings", strip_embeddings_suffix(raw)))
        }
        EmbedKind::OllamaLocal => {
            let raw = creds
                .get("providerSpecificData")
                .and_then(|p| p.get("baseUrl"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(OLLAMA_DEFAULT_HOST);
            let host = raw
                .trim_end_matches('/')
                .trim_end_matches("/v1/embeddings")
                .trim_end_matches("/v1");
            Ok(format!("{host}/v1/embeddings"))
        }
    }
}

fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `Number(dimensions)` — finite and `> 0`, encoded as an integer when it is one
/// (JS `Number(1024)` stringifies as `1024`, not `1024.0`).
fn dim_json(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

fn dimensions_of(body: &Value) -> Option<f64> {
    let n = match body.get("dimensions") {
        Some(Value::Number(n)) => n.as_f64()?,
        Some(Value::String(s)) if !s.is_empty() => s.trim().parse().ok()?,
        _ => return None,
    };
    (n.is_finite() && n > 0.0).then_some(n)
}

/// `body.encoding_format || "float"` — a client value wins, the default fills in.
fn encoding_format_of(body: &Value) -> Value {
    match body.get("encoding_format") {
        Some(v) if db_repos::js_truthy(v) => v.clone(),
        _ => json!("float"),
    }
}

fn openai_embedding_body(
    model: &str,
    input: &Value,
    dims: Option<f64>,
    input_type: Option<&str>,
    encoding_format: Value,
) -> Value {
    let mut out = serde_json::Map::new();
    out.insert("model".into(), json!(model));
    out.insert("input".into(), input.clone());
    out.insert("encoding_format".into(), encoding_format);
    if let Some(d) = dims {
        out.insert("dimensions".into(), dim_json(d));
    }
    if let Some(t) = input_type {
        out.insert("input_type".into(), json!(t));
    }
    Value::Object(out)
}

fn embedding_body(
    kind: EmbedKind,
    provider: &str,
    model: &str,
    input: &Value,
    body: &Value,
) -> Value {
    let dims = dimensions_of(body);
    let encoding_format = encoding_format_of(body);
    let declared: Option<&str> = body.get("input_type").and_then(Value::as_str);
    let input_type = if kind == EmbedKind::Gemini || kind == EmbedKind::OllamaLocal {
        None
    } else {
        let alias = provider_models_core::provider_id_to_alias(provider);
        let params = provider_models_core::model_params(&alias, &json!(model))
            .iter()
            .filter_map(|p| p.as_str().map(str::to_string))
            .collect::<Vec<_>>();
        config_core::embedding::resolve_input_type(Some(&params), declared)
    };

    if kind == EmbedKind::Gemini {
        let path = if model.starts_with("models/") {
            model.to_string()
        } else {
            format!("models/{model}")
        };
        let entry = |text: &Value| {
            let mut o = serde_json::Map::new();
            o.insert("model".into(), json!(path));
            o.insert(
                "content".into(),
                json!({"parts": [{"text": js_string(text)}]}),
            );
            if let Some(d) = dims {
                o.insert("outputDimensionality".into(), dim_json(d));
            }
            Value::Object(o)
        };
        return match input.as_array() {
            Some(items) => json!({ "requests": items.iter().map(entry).collect::<Vec<_>>() }),
            None => entry(input),
        };
    }

    if kind == EmbedKind::OllamaLocal {
        let mut out = serde_json::Map::new();
        out.insert("model".into(), json!(model));
        out.insert("input".into(), input.clone());
        out.insert("encoding_format".into(), encoding_format.clone());
        if let Some(d) = dims {
            out.insert("dimensions".into(), dim_json(d));
        }
        return Value::Object(out);
    }

    openai_embedding_body(model, input, dims, input_type, encoding_format)
}

fn embedding_headers(kind: EmbedKind, provider: &str, creds: &Value) -> Vec<(String, String)> {
    let mut out = vec![("Content-Type".to_string(), "application/json".to_string())];
    let secret = embed_secret(creds);
    match kind {
        EmbedKind::Gemini => {}
        EmbedKind::Github => {
            let secret = copilot_secret(creds);
            if !secret.is_empty() {
                out.push(("Authorization".into(), format!("Bearer {secret}")));
            }
            let copilot = provider_registry::provider_config("github")
                .and_then(|c| c.get("copilot").cloned())
                .unwrap_or(Value::Null);
            let field = |k: &str, d: &str| {
                copilot
                    .get(k)
                    .and_then(Value::as_str)
                    .unwrap_or(d)
                    .to_string()
            };
            out.push(("copilot-integration-id".into(), "vscode-chat".into()));
            out.push((
                "editor-version".into(),
                format!("vscode/{}", field("vscodeVersion", "1.110.0")),
            ));
            out.push((
                "editor-plugin-version".into(),
                format!("copilot-chat/{}", field("chatVersion", "0.38.0")),
            ));
            out.push((
                "user-agent".into(),
                field("userAgent", "GitHubCopilotChat/0.38.0"),
            ));
            out.push((
                "x-github-api-version".into(),
                field("apiVersion", "2025-04-01"),
            ));
        }
        EmbedKind::OllamaLocal => {
            if !secret.is_empty() {
                out.push(("Authorization".into(), format!("Bearer {secret}")));
            }
        }
        _ => {
            if !secret.is_empty() {
                out.push(("Authorization".into(), format!("Bearer {secret}")));
            }
            // `...(cfg.headers || {})` — e.g. openrouter's referer/title pair.
            if let Some(headers) = provider_registry::media_config(provider).and_then(|m| {
                m.get("embeddingConfig")?
                    .get("headers")?
                    .as_object()
                    .cloned()
            }) {
                for (k, v) in headers {
                    out.push((k, js_string(&v)));
                }
            }
        }
    }
    out
}

fn embedding_normalize(kind: EmbedKind, model: &str, body: Value) -> Value {
    if kind != EmbedKind::Gemini {
        return body;
    }
    if body.get("object").and_then(Value::as_str) == Some("list")
        && body.get("data").map(Value::is_array).unwrap_or(false)
    {
        return body;
    }
    let mut items = Vec::new();
    if let Some(embs) = body.get("embeddings").and_then(Value::as_array) {
        for (idx, emb) in embs.iter().enumerate() {
            let values = emb
                .get("values")
                .filter(|v| db_repos::js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!([]));
            items.push(json!({"object": "embedding", "index": idx, "embedding": values}));
        }
    } else if let Some(values) = body
        .get("embedding")
        .and_then(|e| e.get("values"))
        .filter(|v| db_repos::js_truthy(v))
    {
        items.push(json!({"object": "embedding", "index": 0, "embedding": values}));
    }
    json!({
        "object": "list",
        "data": items,
        "model": model,
        "usage": {"prompt_tokens": 0, "total_tokens": 0},
    })
}

/// `parseUpstreamError` — the upstream body's own message, else the status's
/// default text, else `Upstream error: {status}`.
pub(crate) fn upstream_error_message(body_text: &str, status: u16) -> String {
    let message = serde_json::from_str::<Value>(body_text)
        .ok()
        .map(|json| {
            json.get("error")
                .and_then(|e| e.get("message"))
                .or_else(|| json.get("message"))
                .or_else(|| json.get("error"))
                .cloned()
                .unwrap_or_else(|| json!(body_text))
        })
        .unwrap_or_else(|| json!(body_text));
    let text = match message {
        Value::String(s) => s,
        other => other.to_string(),
    };
    if !text.is_empty() {
        return text;
    }
    config_core::error_rules::default_error_message(status)
        .map(str::to_string)
        .unwrap_or_else(|| format!("Upstream error: {status}"))
}

fn embed_timeout_ms() -> u64 {
    config_core::defaults::env_ms(
        std::env::var("FETCH_CONNECT_TIMEOUT_MS").ok().as_deref(),
        config_core::defaults::FETCH_CONNECT_TIMEOUT_MS_DEFAULT,
    )
    .max(1) as u64
}

async fn post_embedding(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    body: &Value,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut req = client
        .post(url)
        .timeout(std::time::Duration::from_millis(embed_timeout_ms()))
        .header(header::CONTENT_TYPE, "application/json");
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    req.json(body).send().await
}

/// One upstream call: build → fetch → (401/403 forced refresh + single retry) →
/// parse → normalize. `Err` carries `(status, message)` for the fallback loop.
#[allow(clippy::too_many_arguments)]
async fn embedding_attempt(
    state: &Arc<AppState>,
    kind: EmbedKind,
    provider: &str,
    model: &str,
    body: &Value,
    creds: &Value,
    api_key: Option<&str>,
    endpoint: &str,
) -> Result<Response, (u16, String)> {
    let mut creds = creds.clone();
    let input = body.get("input").cloned().unwrap_or(Value::Null);
    let mut url = embedding_url(kind, provider, model, &input, &creds)
        .map_err(|e| (400, format!("[{provider}/{model}] {e}")))?;
    let mut request_body = embedding_body(kind, provider, model, &input, body);
    let mut headers = embedding_headers(kind, provider, &creds);

    let mut res = match post_embedding(&state.http, &url, &headers, &request_body).await {
        Ok(r) => r,
        Err(e) => {
            return Err((
                502,
                error_core::format_provider_error(
                    &error_core::JsError::new(e.to_string()),
                    Some("502"),
                ),
            ))
        }
    };

    let status = res.status().as_u16();
    if !crate::chat::accounts::is_no_auth_provider(provider) && matches!(status, 401 | 403) {
        let (fresh, refreshed) =
            crate::services::token_refresh::ensure_fresh_credentials(state, provider, &creds, true)
                .await;
        if refreshed {
            creds = fresh;
            if let Ok(new_url) = embedding_url(kind, provider, model, &input, &creds) {
                url = new_url;
                request_body = embedding_body(kind, provider, model, &input, body);
                headers = embedding_headers(kind, provider, &creds);
                // `catch {}` in the source: a failed retry keeps the original
                // (401/403) response, so its body is what the caller sees.
                if let Ok(retried) =
                    post_embedding(&state.http, &url, &headers, &request_body).await
                {
                    res = retried;
                }
            }
        }
    }

    let status = res.status().as_u16();
    if !(200..300).contains(&status) {
        let text = res.text().await.unwrap_or_default();
        let message = upstream_error_message(&text, status);
        return Err((
            status,
            error_core::format_provider_error(
                &error_core::JsError::new(message),
                Some(&status.to_string()),
            ),
        ));
    }

    let text = res.text().await.unwrap_or_default();
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
        return Err((502, format!("Invalid JSON response from {provider}")));
    };

    // `onRequestSuccess` — the account's error breaker is cleared.
    let connection_id = creds.get("connectionId").and_then(Value::as_str);
    if let Some(id) = connection_id {
        let conn = crate::chat::accounts::connection_for(&state.db, id).unwrap_or(Value::Null);
        let _ = crate::chat::accounts::clear_account_error(state, Some(id), &conn, Some(model));
    }

    let normalized = embedding_normalize(kind, model, parsed);
    if let Some(usage) = normalized.get("usage").and_then(exact_embedding_usage) {
        crate::services::usage_log::record_usage(
            state,
            provider,
            model,
            connection_id,
            api_key,
            Some(endpoint),
            &usage,
            "success",
        );
    }
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header("Access-Control-Allow-Origin", "*")
        .body(Body::from(normalized.to_string()))
        .unwrap_or_else(|_| error_response(StatusCode::BAD_GATEWAY, "Bad upstream response")))
}

async fn embeddings(
    State(state): State<Arc<AppState>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(res) = enforce_api_key(&state, &headers) {
        return res;
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    let Some(model_str) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return error_response(StatusCode::BAD_REQUEST, "Missing model");
    };
    let input = body.get("input").cloned().unwrap_or(Value::Null);
    if !db_repos::js_truthy(&input) {
        return error_response(StatusCode::BAD_REQUEST, "Missing required field: input");
    }
    if !input.is_string() && !input.is_array() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "input must be a string or array of strings",
        );
    }
    let (provider, model) = model_info(&state, model_str);
    if provider.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Invalid model format");
    }
    let ctx = access_ctx(&state, &headers);
    if let Some(res) = enforce_resolved_key(ctx.as_ref(), model_str, &provider, &model) {
        return res;
    }
    let Some(kind) = embedding_adapter(&provider) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("Provider '{provider}' does not support embeddings."),
        );
    };

    let endpoint = uri.path().to_string();
    let provider_id = crate::chat::accounts::resolve_provider_id(&provider);
    let api_key = api_key(&headers);
    let mut excluded: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;

    loop {
        let selection = match get_provider_credentials(
            &state,
            &provider,
            &excluded,
            Some(&model),
            Some(&model),
        ) {
            Ok(s) => s,
            Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
        };
        let creds = match selection {
            Some(Selection::Credentials(mut c)) => {
                let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
                    &state, &provider, &c, false,
                )
                .await;
                c = fresh;
                c["provider"] = json!(provider);
                c
            }
            Some(Selection::AllRateLimited(info)) => {
                let message =
                    last_error.unwrap_or(info.last_error.unwrap_or_else(|| "Unavailable".into()));
                let status = last_status.or(info.last_error_code).unwrap_or(503);
                let now = chrono::Utc::now().timestamp_millis();
                if let Ok(out) = error_core::unavailable_response(
                    status,
                    &format!("[{provider}/{model}] {message}"),
                    &info.retry_after,
                    &info.retry_after_human,
                    &[],
                    now,
                ) {
                    let mut res = (
                        StatusCode::from_u16(out.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                        Json(out.body),
                    )
                        .into_response();
                    for (name, value) in &out.headers {
                        if let (Ok(name), Ok(value)) = (
                            name.parse::<header::HeaderName>(),
                            value.parse::<header::HeaderValue>(),
                        ) {
                            res.headers_mut().insert(name, value);
                        }
                    }
                    res.headers_mut()
                        .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
                    return res;
                }
                return error_response(StatusCode::SERVICE_UNAVAILABLE, &message);
            }
            None => {
                if excluded.is_empty() {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        &format!("No credentials for provider: {provider}"),
                    );
                }
                return error_response(
                    StatusCode::from_u16(
                        last_status.unwrap_or(StatusCode::SERVICE_UNAVAILABLE.as_u16()),
                    )
                    .unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                    last_error.as_deref().unwrap_or("All accounts unavailable"),
                );
            }
        };

        let connection_id = creds
            .get("connectionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        match embedding_attempt(
            &state,
            kind,
            &provider,
            &model,
            &body,
            &creds,
            api_key.as_deref(),
            &endpoint,
        )
        .await
        {
            Ok(res) => return res,
            Err((status, message)) => {
                let should_fallback = crate::chat::accounts::mark_account_unavailable(
                    &state,
                    Some(&connection_id),
                    status,
                    Some(&message),
                    Some(&provider_id),
                    Some(&model),
                    None,
                )
                .unwrap_or(false);
                if should_fallback {
                    excluded.push(connection_id);
                    last_error = Some(message);
                    last_status = Some(status);
                    continue;
                }
                return error_response(
                    StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                    &message,
                );
            }
        }
    }
}

/// `n` is clamped to 1..=4 by every executor-backed image adapter.
fn clamp_image_count(body: &Value) -> usize {
    body.get("n")
        .and_then(|value| value.as_f64())
        .map(|n| n as usize)
        .unwrap_or(1)
        .clamp(1, 4)
}

/// One generated item: inline bytes, or the provider's own URL.
pub enum MediaItem {
    B64(String, String),
    Url(String),
}

impl MediaItem {
    fn from_pair((b64, mime): (String, String)) -> MediaItem {
        MediaItem::B64(b64, mime)
    }

    fn to_json(&self) -> Value {
        match self {
            MediaItem::B64(b64, mime) => {
                let mut item = json!({"b64_json": b64});
                if !mime.is_empty() {
                    item["mime_type"] = json!(mime);
                }
                item
            }
            MediaItem::Url(url) => json!({"url": url}),
        }
    }
}

/// Generated items, or the status and message of a failure.
type MediaOutcome = Result<Vec<MediaItem>, (u16, String)>;

fn collect_image_strings(body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = body.get("images").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().filter(|s| !s.is_empty()) {
                out.push(s.to_string());
            }
        }
    }
    if let Some(s) = body
        .get("image")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.push(s.to_string());
    }
    out
}

/// `handlers/imageProviders/*.js` for the providers whose executor does the work.
async fn executor_image_generation(
    state: &Arc<AppState>,
    provider: &str,
    model: &str,
    body: &Value,
    creds: &Value,
) -> Option<Result<Value, (u16, String)>> {
    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    let size = body.get("size").and_then(Value::as_str);
    let resolution = body.get("resolution").and_then(Value::as_str);
    let ref_images = collect_image_strings(body);
    let opts = executor_runtime::ExecuteOptions::new(
        provider,
        body.clone(),
        false,
        creds.clone(),
        crate::routes::chat::header_env(),
        executor_core::headers::RequestIds {
            request_id: db_repos::new_id(),
            conversation_id: db_repos::new_id(),
            timezone_offset_seconds: 0,
            session_id: None,
        },
    );
    let count = clamp_image_count(body);
    let now_ms = chrono::Utc::now().timestamp_millis();

    let outcome: Option<MediaOutcome> = match provider {
        "muse-web" => Some(
            crate::routes::chat::muse_web::generate_media(
                state,
                &opts,
                &crate::routes::chat::muse_web::MediaRequest {
                    prompt,
                    kind: "image",
                    size,
                    duration: None,
                    count,
                    images: &ref_images,
                },
            )
            .await
            .map(|items| {
                items
                    .into_iter()
                    .map(|item| MediaItem::B64(item.b64, item.mime))
                    .collect()
            })
            .map_err(|error| (502u16, error.message())),
        ),
        "gemini-web" => Some(
            crate::routes::chat::gemini_web::generate_media(&opts, prompt, size, count)
                .await
                .map(|items| items.into_iter().map(MediaItem::from_pair).collect())
                .map_err(|message| (502u16, message)),
        ),
        "grok-web" => Some(
            crate::routes::chat::grok_web::generate_media(
                &opts, prompt, "image", size, None, count,
            )
            .await
            .map(|items| items.into_iter().map(MediaItem::from_pair).collect())
            .map_err(|message| (502u16, message)),
        ),
        "chatgpt-web" => Some(
            crate::routes::chat::chatgpt_web::generate_media(state, &opts, prompt, size, count)
                .await
                .map(|items| items.into_iter().map(MediaItem::from_pair).collect()),
        ),
        "veoaifree-web" => Some(
            crate::routes::chat::veoaifree_web::generate_image_items(&state.http, prompt, size)
                .await
                .map_err(|error| (error.status, error.message)),
        ),
        "uc-web" => Some(
            crate::routes::chat::uc_web::generate_media(
                state,
                &opts,
                &crate::routes::chat::uc_web::MediaRequest {
                    prompt,
                    kind: "image",
                    size,
                    model: Some(model),
                    duration: None,
                    resolution,
                    images: &ref_images,
                },
            )
            .await
            .map(|items| items.into_iter().map(MediaItem::from_pair).collect()),
        ),
        _ => None,
    };

    outcome.map(|result| match result {
        Ok(items) => {
            let data: Vec<Value> = items.iter().map(MediaItem::to_json).collect();
            Ok(json!({"created": now_ms / 1000, "data": data}))
        }
        Err((status, message)) => Err((status, message)),
    })
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ImageKind {
    OpenAi,
    Minimax,
    OpenRouter,
    Recraft,
    VercelAiGateway,
    Xai,
    SenseNova,
    SenseNovaIntl,
    Gemini,
    SdWebUi,
    ComfyUi,
    HuggingFace,
    Nanobanana,
    FalAi,
    StabilityAi,
    BlackForestLabs,
    RunwayMl,
    CloudflareAi,
}

fn image_adapter(provider: &str) -> Option<ImageKind> {
    match provider {
        "openai" => Some(ImageKind::OpenAi),
        "minimax" => Some(ImageKind::Minimax),
        "openrouter" => Some(ImageKind::OpenRouter),
        "recraft" => Some(ImageKind::Recraft),
        "vercel-ai-gateway" => Some(ImageKind::VercelAiGateway),
        "xai" => Some(ImageKind::Xai),
        "sensenova" => Some(ImageKind::SenseNova),
        "sensenova-intl" => Some(ImageKind::SenseNovaIntl),
        "gemini" | "google_ai_studio" => Some(ImageKind::Gemini),
        "sdwebui" => Some(ImageKind::SdWebUi),
        "comfyui" => Some(ImageKind::ComfyUi),
        "huggingface" => Some(ImageKind::HuggingFace),
        "nanobanana" => Some(ImageKind::Nanobanana),
        "fal-ai" => Some(ImageKind::FalAi),
        "stability-ai" => Some(ImageKind::StabilityAi),
        "black-forest-labs" => Some(ImageKind::BlackForestLabs),
        "runwayml" => Some(ImageKind::RunwayMl),
        "cloudflare-ai" => Some(ImageKind::CloudflareAi),
        _ => None,
    }
}

/// Adapters with their own transport (URL/body/parse live in their module), so
/// the generic `image_attempt` builder never runs for them.
fn has_dedicated_image_attempt(provider: &str) -> bool {
    matches!(provider, "codex" | "antigravity")
}

pub(crate) fn size_to_aspect_ratio(size: Option<&str>) -> &'static str {
    match size.unwrap_or("1:1") {
        "1024x1024" => "1:1",
        "1024x1792" => "9:16",
        "1792x1024" => "16:9",
        "1024x1536" => "2:3",
        "1536x1024" => "3:2",
        _ => "1:1",
    }
}

fn parse_size_dims(size: &str, default_w: u64, default_h: u64) -> (u64, u64) {
    if let Some((w_str, h_str)) = size.split_once('x') {
        let w = w_str.parse::<u64>().unwrap_or(default_w);
        let h = h_str.parse::<u64>().unwrap_or(default_h);
        (
            if w == 0 { default_w } else { w },
            if h == 0 { default_h } else { h },
        )
    } else {
        (default_w, default_h)
    }
}

/// SSRF gate for a URL an upstream handed back in its own response body
/// (Fal `status_url`/`response_url`, BFL `polling_url`). Such a URL is
/// attacker-influenced if the upstream is hostile or compromised, so it must
/// resolve to a public address before we fetch it.
async fn ssrf_safe_url(url: &str) -> bool {
    if url.parse::<reqwest::Url>().is_err() {
        return false;
    }
    ssrf_guard_core::assert_public_url_resolved_async(url, |host| async move {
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
    .is_ok()
}

async fn url_to_base64(http: &reqwest::Client, url: &str) -> Result<String, String> {
    if !ssrf_safe_url(url).await {
        return Err("URL not allowed".into());
    }
    let res = http
        .get(url)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| format!("Failed to fetch image: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("Failed to fetch image: {}", res.status().as_u16()));
    }
    let bytes = res
        .bytes()
        .await
        .map_err(|e| format!("Failed to read image bytes: {e}"))?;
    use base64::Engine;
    Ok(base64::engine::general_purpose::STANDARD.encode(&bytes))
}

fn resolve_gemini_image_input(input: &str) -> Option<Value> {
    if input.is_empty() {
        return None;
    }
    if let Some(rest) = input.strip_prefix("data:") {
        if let Some((mime, b64)) = rest.split_once(";base64,") {
            if mime.starts_with("image/") {
                return Some(json!({"inlineData": {"mimeType": mime, "data": b64}}));
            }
        }
    }
    let first = input.chars().next()?;
    if (first.is_ascii_alphanumeric() || first == '+' || first == '/')
        && input.len() > 100
        && !input.starts_with("http")
    {
        return Some(json!({"inlineData": {"mimeType": "image/png", "data": input}}));
    }
    None
}

fn hf_lookup(model: &str) -> Option<Value> {
    let media = provider_registry::media_config("huggingface")?;
    let model_map = media.pointer("/imageConfig/modelMap")?.as_object()?;
    model_map.get(model).cloned()
}

fn hf_mapping_path(entry: &Value) -> Option<String> {
    if let Some(s) = entry.as_str() {
        Some(s.to_string())
    } else {
        entry.get("path").and_then(Value::as_str).map(String::from)
    }
}

fn hf_mapping_task(entry: Option<&Value>) -> &str {
    match entry {
        Some(Value::Object(map)) => map
            .get("task")
            .and_then(Value::as_str)
            .unwrap_or("text-to-image"),
        _ => "text-to-image",
    }
}

async fn hf_source_image(http: &reqwest::Client, body: &Value) -> Result<String, String> {
    let raw = body
        .get("image")
        .or_else(|| body.get("images").and_then(|a| a.get(0)));
    let Some(raw_str) = raw
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(String::new());
    };
    if raw_str.starts_with("http://") || raw_str.starts_with("https://") {
        return url_to_base64(http, raw_str).await;
    }
    if let Some(rest) = raw_str.strip_prefix("data:") {
        if let Some((_, b64)) = rest.split_once(";base64,") {
            return Ok(b64.to_string());
        }
    }
    Ok(raw_str.to_string())
}

fn cf_dimensions(body: &Value) -> (Option<u64>, Option<u64>) {
    let mut w = None;
    let mut h = None;
    if let Some(size) = body.get("size").and_then(Value::as_str) {
        if let Some((w_s, h_s)) = size.split_once('x') {
            if let (Ok(wn), Ok(hn)) = (w_s.parse::<u64>(), h_s.parse::<u64>()) {
                w = Some(wn);
                h = Some(hn);
            }
        }
    }
    if let Some(width) = body.get("width").and_then(Value::as_u64) {
        w = Some(width);
    }
    if let Some(height) = body.get("height").and_then(Value::as_u64) {
        h = Some(height);
    }
    (w, h)
}

async fn resolve_cf_image_input(
    http: &reqwest::Client,
    value: &Value,
) -> Result<(Option<Vec<u8>>, Option<String>), String> {
    if let Some(arr) = value.as_array() {
        let bytes: Vec<u8> = arr
            .iter()
            .filter_map(|v| v.as_u64().map(|n| n as u8))
            .collect();
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        return Ok((Some(bytes), Some(b64)));
    }
    if let Some(s) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        if s.starts_with("http://") || s.starts_with("https://") {
            let b64 = url_to_base64(http, s).await?;
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .unwrap_or_default();
            return Ok((Some(bytes), Some(b64)));
        }
        let b64 = if let Some(rest) = s.strip_prefix("data:") {
            if let Some((_, data)) = rest.split_once(";base64,") {
                data
            } else {
                s
            }
        } else {
            s
        };
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .unwrap_or_default();
        return Ok((Some(bytes), Some(b64.to_string())));
    }
    Ok((None, None))
}

fn cf_image_item_from_string(value: &str) -> Option<Value> {
    if value.is_empty() {
        return None;
    }
    if let Some(rest) = value.strip_prefix("data:") {
        if let Some((_, b64)) = rest.split_once(";base64,") {
            return Some(json!({"b64_json": b64}));
        }
    }
    if value.starts_with("http://") || value.starts_with("https://") {
        return Some(json!({"url": value}));
    }
    Some(json!({"b64_json": value}))
}

fn normalize_cloudflare_response(response_body: Value) -> Value {
    if response_body.get("created").is_some()
        && response_body
            .get("data")
            .and_then(Value::as_array)
            .is_some()
    {
        return response_body;
    }
    let result = response_body.get("result").unwrap_or(&response_body);
    if let Some(responses) = result.get("responses").and_then(Value::as_array) {
        if let Some(first_ok) = responses
            .iter()
            .find(|it| it.get("success") != Some(&Value::Bool(false)))
        {
            if let Some(queued_res) = first_ok.get("result") {
                return normalize_cloudflare_response(queued_res.clone());
            }
        }
    }
    let image_str = if let Some(s) = result.as_str() {
        Some(s)
    } else if let Some(s) = result.get("image").and_then(Value::as_str) {
        Some(s)
    } else if let Some(s) = result.pointer("/data/0/b64_json").and_then(Value::as_str) {
        Some(s)
    } else {
        result.pointer("/data/0/url").and_then(Value::as_str)
    };

    let now_sec = chrono::Utc::now().timestamp();
    let item = image_str.and_then(cf_image_item_from_string);
    json!({
        "created": now_sec,
        "data": if let Some(it) = item { vec![it] } else { vec![] }
    })
}

enum ImageRequestBody {
    Json(Value),
    Multipart { boundary: String, bytes: Vec<u8> },
}

/// The wire shape one adapter puts its body on — the codex adapter picks it per
/// attempt (native Images API JSON vs `/responses` SSE).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ImageTransport {
    JsonBody,
    EventStream,
}

fn image_url(
    kind: ImageKind,
    provider: &str,
    model: &str,
    creds: &Value,
) -> Result<String, String> {
    match kind {
        ImageKind::OpenAi
        | ImageKind::Minimax
        | ImageKind::OpenRouter
        | ImageKind::Recraft
        | ImageKind::VercelAiGateway
        | ImageKind::Xai
        | ImageKind::SenseNova
        | ImageKind::SenseNovaIntl => base_url_for(provider, "imageConfig")
            .ok_or_else(|| format!("Image generation not supported for provider: {provider}")),
        ImageKind::Gemini => {
            let base = "https://generativelanguage.googleapis.com/v1beta/models";
            let key = creds
                .get("apiKey")
                .and_then(Value::as_str)
                .or_else(|| creds.get("accessToken").and_then(Value::as_str))
                .unwrap_or("");
            let model_id = model.trim_start_matches("models/");
            Ok(format!(
                "{base}/{model_id}:generateContent?key={}",
                percent_encoding::percent_encode(key.as_bytes(), URI_COMPONENT)
            ))
        }
        ImageKind::SdWebUi => Ok(base_url_for(provider, "imageConfig")
            .unwrap_or_else(|| "http://localhost:7860/sdapi/v1/txt2img".into())),
        ImageKind::ComfyUi => {
            Ok(base_url_for(provider, "imageConfig")
                .unwrap_or_else(|| "http://localhost:8188".into()))
        }
        ImageKind::HuggingFace => {
            if let Some(custom_base) = creds
                .pointer("/providerSpecificData/baseUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if model.contains("..")
                    || model.contains("//")
                    || model.chars().any(|c| c == '?' || c == '#')
                {
                    return Err(format!("HuggingFace: invalid model ID \"{model}\""));
                }
                let clean = custom_base.trim_end_matches('/');
                return Ok(format!("{clean}/{model}"));
            }
            let entry = hf_lookup(model).ok_or_else(|| {
                format!(
                    "HuggingFace: no HuggingFace router mapping for model \"{model}\". Add it to imageConfig.modelMap in open-sse/providers/registry/huggingface.js, or set a custom base URL on the connection."
                )
            })?;
            let path = hf_mapping_path(&entry).ok_or_else(|| {
                format!("HuggingFace: missing path mapping for model \"{model}\"")
            })?;
            Ok(format!("https://router.huggingface.co/{path}"))
        }
        ImageKind::Nanobanana => {
            Ok("https://api.nanobananaapi.ai/api/v1/nanobanana/generate".into())
        }
        ImageKind::FalAi => Ok(format!("https://queue.fal.run/{model}")),
        ImageKind::StabilityAi => {
            let endpoint = if model.contains("ultra") {
                "ultra"
            } else if model.contains("sd3") {
                "sd3"
            } else {
                "core"
            };
            Ok(format!(
                "https://api.stability.ai/v2beta/stable-image/generate/{endpoint}"
            ))
        }
        ImageKind::BlackForestLabs => Ok(format!("https://api.bfl.ai/v1/{model}")),
        ImageKind::RunwayMl => {
            let path = if model.contains("image") {
                "text_to_image"
            } else {
                "image_to_video"
            };
            Ok(format!("https://api.dev.runwayml.com/v1/{path}"))
        }
        ImageKind::CloudflareAi => {
            let account_id = creds
                .pointer("/providerSpecificData/accountId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "cloudflare-ai requires accountId in providerSpecificData".to_string()
                })?;
            Ok(format!(
                "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/run/{model}"
            ))
        }
    }
}

fn image_headers(
    kind: ImageKind,
    provider: &str,
    creds: &Value,
    is_multipart: bool,
) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    let key = creds
        .get("apiKey")
        .and_then(Value::as_str)
        .or_else(|| creds.get("accessToken").and_then(Value::as_str))
        .unwrap_or("");

    match kind {
        ImageKind::OpenAi
        | ImageKind::Minimax
        | ImageKind::OpenRouter
        | ImageKind::Recraft
        | ImageKind::VercelAiGateway
        | ImageKind::Xai
        | ImageKind::SenseNova
        | ImageKind::SenseNovaIntl => {
            headers.push(("Content-Type".into(), "application/json".into()));
            let media = provider_registry::media_config(provider).unwrap_or(Value::Null);
            if let Some(extra) = media
                .pointer("/imageConfig/headers")
                .and_then(Value::as_object)
            {
                for (k, v) in extra {
                    if let Some(vs) = v.as_str() {
                        headers.push((k.clone(), vs.to_string()));
                    }
                }
            }
            if !key.is_empty() {
                headers.push(("Authorization".into(), format!("Bearer {key}")));
            }
        }
        ImageKind::Gemini | ImageKind::SdWebUi | ImageKind::ComfyUi => {
            headers.push(("Content-Type".into(), "application/json".into()));
        }
        ImageKind::HuggingFace | ImageKind::Nanobanana => {
            headers.push(("Content-Type".into(), "application/json".into()));
            if !key.is_empty() {
                headers.push(("Authorization".into(), format!("Bearer {key}")));
            }
        }
        ImageKind::FalAi => {
            headers.push(("Content-Type".into(), "application/json".into()));
            if !key.is_empty() {
                headers.push(("Authorization".into(), format!("Key {key}")));
            }
        }
        ImageKind::StabilityAi => {
            headers.push(("Content-Type".into(), "application/json".into()));
            headers.push(("Accept".into(), "application/json".into()));
            if !key.is_empty() {
                headers.push(("Authorization".into(), format!("Bearer {key}")));
            }
        }
        ImageKind::BlackForestLabs => {
            headers.push(("Content-Type".into(), "application/json".into()));
            if !key.is_empty() {
                headers.push(("x-key".into(), key.to_string()));
            }
        }
        ImageKind::RunwayMl => {
            headers.push(("Content-Type".into(), "application/json".into()));
            headers.push(("X-Runway-Version".into(), "2024-11-06".into()));
            if !key.is_empty() {
                headers.push(("Authorization".into(), format!("Bearer {key}")));
            }
        }
        ImageKind::CloudflareAi => {
            if !is_multipart {
                headers.push(("Content-Type".into(), "application/json".into()));
            }
            if !key.is_empty() {
                headers.push(("Authorization".into(), format!("Bearer {key}")));
            }
        }
    }
    headers
}

async fn image_body(
    kind: ImageKind,
    provider: &str,
    model: &str,
    body: &Value,
    http: &reqwest::Client,
) -> Result<ImageRequestBody, String> {
    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    match kind {
        ImageKind::OpenAi
        | ImageKind::Minimax
        | ImageKind::OpenRouter
        | ImageKind::Recraft
        | ImageKind::VercelAiGateway
        | ImageKind::Xai
        | ImageKind::SenseNova
        | ImageKind::SenseNovaIntl => {
            let n = body.get("n").and_then(Value::as_u64).unwrap_or(1);
            let size = body
                .get("size")
                .and_then(Value::as_str)
                .unwrap_or("1024x1024");
            let output_format = body.get("output_format").cloned().unwrap_or(Value::Null);
            let mut full = json!({
                "model": model,
                "prompt": prompt,
                "n": n,
                "size": size,
            });
            if !output_format.is_null() {
                full["output_format"] = output_format;
            }
            if let Some(q) = body.get("quality") {
                full["quality"] = q.clone();
            }
            if let Some(s) = body.get("style") {
                full["style"] = s.clone();
            }
            if let Some(rf) = body.get("response_format") {
                full["response_format"] = rf.clone();
            }

            let media = provider_registry::media_config(provider).unwrap_or(Value::Null);
            let body_fields = media
                .pointer("/imageConfig/bodyFields")
                .and_then(Value::as_array);

            for field in ["output_format", "watermark", "prompt_extend"] {
                if let Some(bfs) = body_fields {
                    if bfs.iter().any(|v| v.as_str() == Some(field)) {
                        if let Some(val) = body.get(field) {
                            full[field] = val.clone();
                        }
                    }
                }
            }

            let final_payload = if let Some(bfs) = body_fields {
                let mut req = serde_json::Map::new();
                for f in bfs.iter().filter_map(Value::as_str) {
                    if let Some(v) = full.get(f) {
                        req.insert(f.to_string(), v.clone());
                    }
                }
                Value::Object(req)
            } else {
                full
            };
            Ok(ImageRequestBody::Json(final_payload))
        }
        ImageKind::Gemini => {
            let mut parts = vec![json!({"text": prompt})];
            let image_input = body
                .get("image")
                .or_else(|| body.get("images").and_then(|a| a.get(0)));
            if let Some(input_str) = image_input.and_then(Value::as_str) {
                if let Some(inline) = resolve_gemini_image_input(input_str) {
                    parts.insert(0, inline);
                }
            }
            Ok(ImageRequestBody::Json(json!({
                "contents": [{"parts": parts}],
                "generationConfig": {"responseModalities": ["TEXT", "IMAGE"]}
            })))
        }
        ImageKind::SdWebUi => {
            let n = body.get("n").and_then(Value::as_u64).unwrap_or(1);
            let size = body
                .get("size")
                .and_then(Value::as_str)
                .unwrap_or("1024x1024");
            let (width, height) = parse_size_dims(size, 512, 512);
            Ok(ImageRequestBody::Json(json!({
                "prompt": prompt,
                "width": width,
                "height": height,
                "steps": 20,
                "batch_size": n
            })))
        }
        ImageKind::ComfyUi => Ok(ImageRequestBody::Json(json!({"prompt": prompt}))),
        ImageKind::HuggingFace => {
            let entry = hf_lookup(model);
            let task = hf_mapping_task(entry.as_ref());
            if task == "image-to-image" {
                let image = hf_source_image(http, body).await?;
                if image.is_empty() {
                    return Err(format!(
                        "HuggingFace: model \"{model}\" requires a source image. Send it as \"image\" (or \"images\") in the request body."
                    ));
                }
                Ok(ImageRequestBody::Json(json!({
                    "inputs": image,
                    "parameters": {"prompt": prompt}
                })))
            } else {
                Ok(ImageRequestBody::Json(json!({"inputs": prompt})))
            }
        }
        ImageKind::Nanobanana => {
            let ratio = size_to_aspect_ratio(body.get("size").and_then(Value::as_str));
            let is_edit = body.get("image").is_some()
                || body
                    .get("images")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty());
            let num_images = body.get("n").and_then(Value::as_u64).unwrap_or(1);
            let mut req = json!({
                "prompt": prompt,
                "type": if is_edit { "IMAGETOIAMGE" } else { "TEXTTOIAMGE" },
                "numImages": num_images,
                "image_size": ratio,
                "callBackUrl": "https://localhost/callback"
            });
            if is_edit {
                let mut urls = Vec::new();
                if let Some(imgs) = body.get("images").and_then(Value::as_array) {
                    for img in imgs {
                        if let Some(s) = img.as_str() {
                            urls.push(json!(s));
                        }
                    }
                }
                if let Some(img) = body.get("image").and_then(Value::as_str) {
                    urls.push(json!(img));
                }
                req["imageUrls"] = Value::Array(urls);
            }
            Ok(ImageRequestBody::Json(req))
        }
        ImageKind::FalAi => {
            let mut req = json!({
                "prompt": prompt,
                "num_images": body.get("n").and_then(Value::as_u64).unwrap_or(1)
            });
            if let Some(size) = body.get("size").and_then(Value::as_str) {
                req["image_size"] = json!(size_to_aspect_ratio(Some(size)));
            }
            if let Some(img) = body.get("image") {
                req["image_url"] = img.clone();
            }
            Ok(ImageRequestBody::Json(req))
        }
        ImageKind::StabilityAi => {
            let output_format = body
                .get("output_format")
                .and_then(Value::as_str)
                .unwrap_or("png")
                .to_lowercase();
            let mut req = json!({
                "prompt": prompt,
                "output_format": output_format
            });
            if let Some(size) = body.get("size").and_then(Value::as_str) {
                req["aspect_ratio"] = json!(size_to_aspect_ratio(Some(size)));
            }
            if let Some(style) = body.get("style") {
                req["style_preset"] = style.clone();
            }
            if model.contains("sd3") {
                req["model"] = json!(model);
            }
            Ok(ImageRequestBody::Json(req))
        }
        ImageKind::BlackForestLabs => {
            let mut req = json!({"prompt": prompt});
            if let Some(size) = body.get("size").and_then(Value::as_str) {
                let (w, h) = parse_size_dims(size, 0, 0);
                if w > 0 {
                    req["width"] = json!(w);
                }
                if h > 0 {
                    req["height"] = json!(h);
                }
            }
            if let Some(img) = body.get("image") {
                req["image_prompt"] = img.clone();
            }
            Ok(ImageRequestBody::Json(req))
        }
        ImageKind::RunwayMl => {
            let is_video = !model.contains("image");
            let ratio = size_to_aspect_ratio(body.get("size").and_then(Value::as_str));
            if is_video {
                let mut req = json!({
                    "promptText": prompt,
                    "model": model,
                    "ratio": ratio,
                    "duration": 5
                });
                if let Some(img) = body.get("image").and_then(Value::as_str) {
                    req["promptImage"] = json!(img);
                }
                Ok(ImageRequestBody::Json(req))
            } else {
                let mut req = json!({
                    "promptText": prompt,
                    "model": model,
                    "ratio": ratio
                });
                if let Some(img) = body.get("image").and_then(Value::as_str) {
                    req["referenceImages"] = json!([{"uri": img}]);
                }
                Ok(ImageRequestBody::Json(req))
            }
        }
        ImageKind::CloudflareAi => {
            let is_multipart = matches!(
                model,
                "@cf/black-forest-labs/flux-2-dev"
                    | "@cf/black-forest-labs/flux-2-klein-4b"
                    | "@cf/black-forest-labs/flux-2-klein-9b"
            );
            if is_multipart {
                let boundary = format!(
                    "----RustrouterBoundary{:x}",
                    chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
                );
                let mut parts: Vec<(String, String)> = Vec::new();
                parts.push(("prompt".into(), prompt.to_string()));
                let (w, h) = cf_dimensions(body);
                if let Some(width) = w {
                    parts.push(("width".into(), width.to_string()));
                }
                if let Some(height) = h {
                    parts.push(("height".into(), height.to_string()));
                }
                for key in [
                    "negative_prompt",
                    "guidance",
                    "seed",
                    "num_steps",
                    "steps",
                    "strength",
                ] {
                    if let Some(v) = body.get(key) {
                        if !v.is_null() {
                            if let Some(s) = v.as_str() {
                                if !s.is_empty() {
                                    parts.push((key.to_string(), s.to_string()));
                                }
                            } else {
                                parts.push((key.to_string(), v.to_string()));
                            }
                        }
                    }
                }
                let mut bytes = Vec::new();
                for (name, val) in parts {
                    bytes.extend_from_slice(
                        format!(
                            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{val}\r\n"
                        )
                        .as_bytes(),
                    );
                }
                bytes.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                Ok(ImageRequestBody::Multipart { boundary, bytes })
            } else {
                let mut req = json!({"prompt": prompt});
                let (w, h) = cf_dimensions(body);
                if let Some(width) = w {
                    req["width"] = json!(width);
                }
                if let Some(height) = h {
                    req["height"] = json!(height);
                }
                for key in [
                    "negative_prompt",
                    "guidance",
                    "seed",
                    "num_steps",
                    "steps",
                    "strength",
                ] {
                    if let Some(v) = body.get(key) {
                        if !v.is_null() && v.as_str() != Some("") {
                            req[key] = v.clone();
                        }
                    }
                }
                if let Some(img) = body.get("image") {
                    let (bytes_arr, b64_str) = resolve_cf_image_input(http, img).await?;
                    if let (Some(b), Some(s)) = (bytes_arr, b64_str) {
                        req["image_b64"] = json!(s);
                        req["image"] = json!(b);
                    }
                }
                let mask = body
                    .get("mask_image")
                    .or_else(|| body.get("maskImage"))
                    .or_else(|| body.get("mask"));
                if let Some(m) = mask {
                    let (bytes_arr, b64_str) = resolve_cf_image_input(http, m).await?;
                    if let (Some(b), Some(s)) = (bytes_arr, b64_str) {
                        req["mask_b64"] = json!(s);
                        req["mask"] = json!(b);
                        req["mask_image"] = json!(b);
                    }
                }
                Ok(ImageRequestBody::Json(req))
            }
        }
    }
}

async fn image_parse(
    http: &reqwest::Client,
    kind: ImageKind,
    res: reqwest::Response,
    headers: &[(String, String)],
) -> Result<Value, String> {
    match kind {
        ImageKind::HuggingFace => {
            let bytes = res
                .bytes()
                .await
                .map_err(|e| format!("Invalid response from huggingface: {e}"))?;
            use base64::Engine;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let now_sec = chrono::Utc::now().timestamp();
            Ok(json!({"created": now_sec, "data": [{"b64_json": b64}]}))
        }
        ImageKind::CloudflareAi => {
            let content_type = res
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_lowercase();
            if content_type.starts_with("image/") {
                let bytes = res
                    .bytes()
                    .await
                    .map_err(|e| format!("Invalid response from cloudflare-ai: {e}"))?;
                use base64::Engine;
                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                let now_sec = chrono::Utc::now().timestamp();
                Ok(json!({"created": now_sec, "data": [{"b64_json": b64}]}))
            } else {
                let text = res
                    .text()
                    .await
                    .map_err(|e| format!("Invalid response from cloudflare-ai: {e}"))?;
                let json = serde_json::from_str::<Value>(&text)
                    .map_err(|e| format!("Invalid response from cloudflare-ai: {e}"))?;
                Ok(normalize_cloudflare_response(json))
            }
        }
        ImageKind::Nanobanana => {
            let text = res
                .text()
                .await
                .map_err(|e| format!("Invalid response from nanobanana: {e}"))?;
            let submit_data = serde_json::from_str::<Value>(&text)
                .map_err(|e| format!("Invalid response from nanobanana: {e}"))?;
            if submit_data.get("code").and_then(Value::as_i64) != Some(200) {
                let msg = submit_data
                    .get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or("NanoBanana submit failed");
                return Err(msg.to_string());
            }
            let task_id = submit_data
                .pointer("/data/taskId")
                .and_then(Value::as_str)
                .ok_or_else(|| "NanoBanana: no taskId returned".to_string())?;
            let poll_base = "https://api.nanobananaapi.ai/api/v1/nanobanana/record-info";
            let poll_url = format!(
                "{poll_base}?taskId={}",
                percent_encoding::percent_encode(task_id.as_bytes(), URI_COMPONENT)
            );
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(120_000);
            while tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
                let mut req = http.get(&poll_url);
                for (k, v) in headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                let r = req
                    .send()
                    .await
                    .map_err(|e| format!("NanoBanana poll error: {e}"))?;
                if !r.status().is_success() {
                    return Err(format!("NanoBanana status {}", r.status().as_u16()));
                }
                let s = r
                    .json::<Value>()
                    .await
                    .map_err(|e| format!("NanoBanana poll JSON error: {e}"))?;
                let flag = s.pointer("/data/successFlag").and_then(Value::as_i64);
                if flag == Some(1) {
                    return Ok(s.get("data").cloned().unwrap_or(Value::Null));
                }
                if flag == Some(2) || flag == Some(3) {
                    let err = s
                        .pointer("/data/errorMessage")
                        .and_then(Value::as_str)
                        .unwrap_or("NanoBanana generation failed");
                    return Err(err.to_string());
                }
            }
            Err("NanoBanana polling timeout".to_string())
        }
        ImageKind::FalAi => {
            let text = res
                .text()
                .await
                .map_err(|e| format!("Invalid response from fal-ai: {e}"))?;
            let submit_data = serde_json::from_str::<Value>(&text)
                .map_err(|e| format!("Invalid response from fal-ai: {e}"))?;
            let status_url = submit_data
                .get("status_url")
                .and_then(Value::as_str)
                .ok_or_else(|| "Fal: no status_url returned".to_string())?
                .to_string();
            let response_url = submit_data
                .get("response_url")
                .and_then(Value::as_str)
                .ok_or_else(|| "Fal: no response_url returned".to_string())?
                .to_string();
            if !ssrf_safe_url(&status_url).await || !ssrf_safe_url(&response_url).await {
                return Err("URL not allowed".into());
            }
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(120_000);
            while tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
                let mut req = http.get(&status_url);
                for (k, v) in headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                let r = req
                    .send()
                    .await
                    .map_err(|e| format!("Fal poll error: {e}"))?;
                if !r.status().is_success() {
                    return Err(format!("Fal status {}", r.status().as_u16()));
                }
                let s = r
                    .json::<Value>()
                    .await
                    .map_err(|e| format!("Fal poll JSON error: {e}"))?;
                if s.get("status").and_then(Value::as_str) == Some("COMPLETED") {
                    let mut req_resp = http.get(&response_url);
                    for (k, v) in headers {
                        req_resp = req_resp.header(k.as_str(), v.as_str());
                    }
                    let fr = req_resp
                        .send()
                        .await
                        .map_err(|e| format!("Fal response fetch error: {e}"))?;
                    return fr
                        .json::<Value>()
                        .await
                        .map_err(|e| format!("Fal response JSON error: {e}"));
                }
                if s.get("status").and_then(Value::as_str) == Some("FAILED") {
                    let err = s
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("Fal generation failed");
                    return Err(err.to_string());
                }
            }
            Err("Fal polling timeout".to_string())
        }
        ImageKind::BlackForestLabs => {
            let text = res
                .text()
                .await
                .map_err(|e| format!("Invalid response from black-forest-labs: {e}"))?;
            let submit_data = serde_json::from_str::<Value>(&text)
                .map_err(|e| format!("Invalid response from black-forest-labs: {e}"))?;
            let polling_url = submit_data
                .get("polling_url")
                .and_then(Value::as_str)
                .ok_or_else(|| "BFL: no polling_url returned".to_string())?
                .to_string();
            if !ssrf_safe_url(&polling_url).await {
                return Err("URL not allowed".into());
            }
            let x_key = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("x-key"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(120_000);
            while tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
                let r = http
                    .get(&polling_url)
                    .header("x-key", x_key)
                    .header("Accept", "application/json")
                    .send()
                    .await
                    .map_err(|e| format!("BFL poll error: {e}"))?;
                if !r.status().is_success() {
                    return Err(format!("BFL status {}", r.status().as_u16()));
                }
                let s = r
                    .json::<Value>()
                    .await
                    .map_err(|e| format!("BFL poll JSON error: {e}"))?;
                if s.get("status").and_then(Value::as_str) == Some("Ready") {
                    return Ok(s);
                }
                if matches!(
                    s.get("status").and_then(Value::as_str),
                    Some("Error") | Some("Failed")
                ) {
                    let err = s
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("BFL generation failed");
                    return Err(err.to_string());
                }
            }
            Err("BFL polling timeout".to_string())
        }
        ImageKind::RunwayMl => {
            let text = res
                .text()
                .await
                .map_err(|e| format!("Invalid response from runwayml: {e}"))?;
            let submit_data = serde_json::from_str::<Value>(&text)
                .map_err(|e| format!("Invalid response from runwayml: {e}"))?;
            let task_id = submit_data
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Runway: no task id returned".to_string())?;
            let task_url = format!("https://api.dev.runwayml.com/v1/tasks/{task_id}");
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(120_000);
            while tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
                let mut req = http.get(&task_url);
                for (k, v) in headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                let r = req
                    .send()
                    .await
                    .map_err(|e| format!("Runway poll error: {e}"))?;
                if !r.status().is_success() {
                    return Err(format!("Runway status {}", r.status().as_u16()));
                }
                let s = r
                    .json::<Value>()
                    .await
                    .map_err(|e| format!("Runway poll JSON error: {e}"))?;
                if s.get("status").and_then(Value::as_str) == Some("SUCCEEDED") {
                    return Ok(s);
                }
                if matches!(
                    s.get("status").and_then(Value::as_str),
                    Some("FAILED") | Some("CANCELLED")
                ) {
                    let err = s
                        .get("failure")
                        .and_then(Value::as_str)
                        .unwrap_or("Runway task failed");
                    return Err(err.to_string());
                }
            }
            Err("Runway polling timeout".to_string())
        }
        _ => {
            let text = res
                .text()
                .await
                .map_err(|e| format!("Invalid response: {e}"))?;
            serde_json::from_str::<Value>(&text).map_err(|e| format!("Invalid JSON response: {e}"))
        }
    }
}

fn image_normalize(kind: ImageKind, parsed: Value, prompt: &str) -> Value {
    let now_sec = chrono::Utc::now().timestamp();
    match kind {
        ImageKind::Gemini => {
            let parts = parsed
                .pointer("/candidates/0/content/parts")
                .and_then(Value::as_array);
            let mut images = Vec::new();
            if let Some(list) = parts {
                for p in list {
                    if let Some(data) = p.pointer("/inlineData/data").and_then(Value::as_str) {
                        images.push(json!({"b64_json": data}));
                    }
                }
            }
            json!({
                "created": now_sec,
                "data": if !images.is_empty() { images } else { vec![json!({"b64_json": "", "revised_prompt": prompt})] }
            })
        }
        ImageKind::SdWebUi => {
            let images = parsed
                .get("images")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|img| img.as_str())
                        .map(|s| json!({"b64_json": s}))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            json!({"created": now_sec, "data": images})
        }
        ImageKind::Nanobanana => {
            let url = parsed
                .pointer("/response/resultImageUrl")
                .or_else(|| parsed.pointer("/response/originImageUrl"))
                .and_then(Value::as_str);
            if let Some(u) = url {
                json!({"created": now_sec, "data": [{"url": u, "revised_prompt": prompt}]})
            } else {
                json!({"created": now_sec, "data": []})
            }
        }
        ImageKind::FalAi => {
            let images = if let Some(arr) = parsed.get("images").and_then(Value::as_array) {
                arr.iter()
                    .map(|item| {
                        let u = item
                            .get("url")
                            .and_then(Value::as_str)
                            .or_else(|| item.as_str())
                            .unwrap_or("");
                        json!({"url": u})
                    })
                    .collect()
            } else if let Some(item) = parsed.get("image") {
                let u = item
                    .get("url")
                    .and_then(Value::as_str)
                    .or_else(|| item.as_str())
                    .unwrap_or("");
                vec![json!({"url": u})]
            } else {
                Vec::new()
            };
            json!({"created": now_sec, "data": images})
        }
        ImageKind::StabilityAi => {
            if let Some(img) = parsed.get("image").and_then(Value::as_str) {
                json!({"created": now_sec, "data": [{"b64_json": img}]})
            } else {
                json!({"created": now_sec, "data": []})
            }
        }
        ImageKind::BlackForestLabs => {
            if let Some(sample) = parsed.pointer("/result/sample").and_then(Value::as_str) {
                json!({"created": now_sec, "data": [{"url": sample}]})
            } else {
                json!({"created": now_sec, "data": []})
            }
        }
        ImageKind::RunwayMl => {
            let outputs = parsed
                .get("output")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|it| it.as_str())
                        .map(|u| json!({"url": u}))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            json!({"created": now_sec, "data": outputs})
        }
        ImageKind::CloudflareAi => normalize_cloudflare_response(parsed),
        _ => parsed,
    }
}

pub(crate) async fn format_image_response(
    http: &reqwest::Client,
    final_body: &Value,
    binary_output: bool,
    output_format: Option<&str>,
) -> Response {
    if binary_output {
        if let Some(first) = final_body.pointer("/data/0") {
            let mut b64 = first
                .get("b64_json")
                .and_then(Value::as_str)
                .map(String::from);
            if b64.as_deref().unwrap_or("").is_empty() {
                if let Some(url) = first.get("url").and_then(Value::as_str) {
                    if let Ok(fetched_b64) = url_to_base64(http, url).await {
                        b64 = Some(fetched_b64);
                    }
                }
            }
            if let Some(b64_str) = b64 {
                use base64::Engine;
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64_str.trim())
                {
                    let fmt = output_format.unwrap_or("png").to_lowercase();
                    let mime = match fmt.as_str() {
                        "jpeg" | "jpg" => "image/jpeg",
                        "webp" => "image/webp",
                        _ => "image/png",
                    };
                    let filename = match fmt.as_str() {
                        "jpeg" => "image.jpg".to_string(),
                        _ => format!("image.{fmt}"),
                    };
                    let mut res = (StatusCode::OK, bytes).into_response();
                    res.headers_mut()
                        .insert(header::CONTENT_TYPE, mime.parse().unwrap());
                    res.headers_mut().insert(
                        header::CONTENT_DISPOSITION,
                        format!("inline; filename=\"{filename}\"").parse().unwrap(),
                    );
                    res.headers_mut()
                        .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
                    return res;
                }
            }
        }
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header("Access-Control-Allow-Origin", "*")
        .body(Body::from(final_body.to_string()))
        .unwrap_or_else(|_| error_response(StatusCode::BAD_GATEWAY, "Bad upstream response"))
}

fn is_zero_content_image(body: &Value) -> bool {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return false;
    };
    if data.is_empty() {
        return true;
    }
    let first = &data[0];
    let has_b64 = first
        .get("b64_json")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let has_url = first
        .get("url")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    !has_b64 && !has_url
}

#[derive(Debug)]
pub struct ImageFailure {
    pub status: u16,
    pub message: String,
    pub raw_response: Option<Box<Response>>,
    /// Exact upstream reset (quota / rate limit), when the error carried one.
    pub resets_at_ms: Option<i64>,
}

async fn image_attempt(
    state: &Arc<AppState>,
    kind: ImageKind,
    provider: &str,
    model: &str,
    body: &Value,
    creds: &Value,
    binary_output: bool,
) -> Result<Response, ImageFailure> {
    let mut creds = creds.clone();
    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    let is_cf_multipart = kind == ImageKind::CloudflareAi
        && matches!(
            model,
            "@cf/black-forest-labs/flux-2-dev"
                | "@cf/black-forest-labs/flux-2-klein-4b"
                | "@cf/black-forest-labs/flux-2-klein-9b"
        );

    let mut url = image_url(kind, provider, model, &creds).map_err(|e| ImageFailure {
        status: 400,
        message: e,
        raw_response: None,
        resets_at_ms: None,
    })?;
    let mut request_body = image_body(kind, provider, model, body, &state.http)
        .await
        .map_err(|e| ImageFailure {
            status: 400,
            message: e,
            raw_response: None,
            resets_at_ms: None,
        })?;
    let mut headers = image_headers(kind, provider, &creds, is_cf_multipart);

    let send_req = |u: &str, h: &[(String, String)], b: &ImageRequestBody| {
        let mut req = state
            .http
            .post(u)
            .timeout(std::time::Duration::from_secs(300));
        for (k, v) in h {
            req = req.header(k.as_str(), v.as_str());
        }
        match b {
            ImageRequestBody::Json(val) => req.json(val),
            ImageRequestBody::Multipart { boundary, bytes } => req
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(bytes.clone()),
        }
    };

    let mut res = match send_req(&url, &headers, &request_body).send().await {
        Ok(r) => r,
        Err(e) => {
            let msg = error_core::format_provider_error(
                &error_core::JsError::new(e.to_string()),
                Some("502"),
            );
            return Err(ImageFailure {
                status: 502,
                message: msg,
                raw_response: None,
                resets_at_ms: None,
            });
        }
    };

    let status = res.status().as_u16();
    if !crate::chat::accounts::is_no_auth_provider(provider) && matches!(status, 401 | 403) {
        let (fresh, refreshed) =
            crate::services::token_refresh::ensure_fresh_credentials(state, provider, &creds, true)
                .await;
        if refreshed {
            creds = fresh;
            if let Ok(new_url) = image_url(kind, provider, model, &creds) {
                url = new_url;
                if let Ok(new_body) = image_body(kind, provider, model, body, &state.http).await {
                    request_body = new_body;
                    headers = image_headers(kind, provider, &creds, is_cf_multipart);
                    if let Ok(retried) = send_req(&url, &headers, &request_body).send().await {
                        res = retried;
                    }
                }
            }
        }
    }

    let status = res.status().as_u16();
    if !(200..300).contains(&status) {
        let retry_after = res
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let text = res.text().await.unwrap_or_default();
        let message = upstream_error_message(&text, status);
        let formatted = error_core::format_provider_error(
            &error_core::JsError::new(message),
            Some(&status.to_string()),
        );
        let mut builder = Response::builder()
            .status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY))
            .header(header::CONTENT_TYPE, "application/json")
            .header("Access-Control-Allow-Origin", "*");
        if let Some(ref ra) = retry_after {
            if let Ok(val) = header::HeaderValue::from_str(ra) {
                builder = builder.header("retry-after", val);
            }
        }
        let error_json = error_core::build_error_body(status, Some(&formatted));
        let raw_res = builder
            .body(Body::from(error_json.to_string()))
            .ok()
            .map(Box::new);
        return Err(ImageFailure {
            status,
            message: formatted,
            raw_response: raw_res,
            resets_at_ms: None,
        });
    }

    let parsed = match image_parse(&state.http, kind, res, &headers).await {
        Ok(v) => v,
        Err(e) => {
            let msg = error_core::format_provider_error(&error_core::JsError::new(e), Some("502"));
            return Err(ImageFailure {
                status: 502,
                message: msg,
                raw_response: None,
                resets_at_ms: None,
            });
        }
    };

    let connection_id = creds.get("connectionId").and_then(Value::as_str);
    if let Some(id) = connection_id {
        let conn = crate::chat::accounts::connection_for(&state.db, id).unwrap_or(Value::Null);
        let _ = crate::chat::accounts::clear_account_error(state, Some(id), &conn, Some(model));
    }

    let normalized = image_normalize(kind, parsed.clone(), prompt);
    let final_body = if normalized.get("created").is_some()
        && normalized.get("data").and_then(Value::as_array).is_some()
    {
        normalized
    } else {
        parsed
    };

    let output_format = body.get("output_format").and_then(Value::as_str);
    Ok(format_image_response(&state.http, &final_body, binary_output, output_format).await)
}

/// `onCredentialsRefreshed` + `onRequestSuccess` for the codex lane: the
/// rotated access token / apiKey is persisted when a refresh changed it, then
/// the account's error breaker clears. Mirrors `updateProviderCredentials` in
/// the source's `handleSingleModelImage`.
async fn persist_codex_rotated(
    state: &Arc<AppState>,
    connection_id: &str,
    creds: &Value,
    fresh: &Value,
    model: &str,
) {
    let fresh_token = fresh
        .get("accessToken")
        .or_else(|| fresh.get("apiKey"))
        .and_then(Value::as_str);
    let prior_token = creds
        .get("accessToken")
        .or_else(|| creds.get("apiKey"))
        .and_then(Value::as_str);
    if let (Some(new_token), Some(old_token)) = (fresh_token, prior_token) {
        if new_token != old_token && !new_token.is_empty() {
            let update = json!({"accessToken": new_token});
            let now = db_repos::now_iso();
            let _ = db_repos::connections::update_provider_connection(
                &state.db,
                connection_id,
                &update,
                &now,
            );
        }
    }
    crate::chat::accounts::clear_breaker(state, connection_id, model);
}

fn codex_error_failure(status: u16, text: &str, retry_after: Option<&str>) -> ImageFailure {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let message = upstream_error_message(text, status);
    let formatted = error_core::format_provider_error(
        &error_core::JsError::new(message),
        Some(&status.to_string()),
    );
    let resets_at_ms = codex_executor_core::parse_error(status, text, now_ms)
        .and_then(|parsed| parsed.resets_at_ms);
    let error_json = error_core::build_error_body(status, Some(&formatted));
    let mut builder = Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY))
        .header(header::CONTENT_TYPE, "application/json")
        .header("Access-Control-Allow-Origin", "*");
    if let Some(ra) = retry_after {
        if let Ok(val) = header::HeaderValue::from_str(ra) {
            builder = builder.header("retry-after", val);
        }
    }
    let raw_res = builder
        .body(Body::from(error_json.to_string()))
        .ok()
        .map(Box::new);
    ImageFailure {
        status,
        message: formatted,
        raw_response: raw_res,
        resets_at_ms,
    }
}

/// `handlers/imageProviders/codex.js` — `handleSingleModelImage`'s codex lane.
/// Routes to the native Images API or `/responses`, re-streams the SSE to a
/// streaming client, and applies the `gpt-6-sol` → `gpt-5.6-terra` fallback.
#[allow(clippy::too_many_arguments)]
async fn codex_image_attempt(
    state: &Arc<AppState>,
    provider: &str,
    model: &str,
    body: &Value,
    creds: &Value,
    wants_stream: bool,
    binary_output: bool,
    api_key: Option<&str>,
    endpoint: Option<&str>,
) -> Result<Response, ImageFailure> {
    let mut creds = creds.clone();
    let attempt = crate::routes::codex_image::plan_transport(model, body);
    let request_body = attempt.body.clone();
    let mut headers = crate::routes::codex_image::headers(&creds, &request_body);

    let send = |u: &str, h: &[(String, String)], b: &Value| {
        let mut req = state
            .http
            .post(u)
            .timeout(std::time::Duration::from_secs(300));
        for (k, v) in h {
            req = req.header(k.as_str(), v.as_str());
        }
        req.json(b)
    };

    let mut res = match send(&attempt.url, &headers, &request_body).send().await {
        Ok(r) => r,
        Err(e) => {
            let msg = error_core::format_provider_error(
                &error_core::JsError::new(e.to_string()),
                Some("502"),
            );
            return Err(ImageFailure {
                status: 502,
                message: msg,
                raw_response: None,
                resets_at_ms: None,
            });
        }
    };

    if matches!(res.status().as_u16(), 401 | 403) {
        let (fresh, refreshed) =
            crate::services::token_refresh::ensure_fresh_credentials(state, provider, &creds, true)
                .await;
        if refreshed {
            let prior = creds.clone();
            creds = fresh;
            headers = crate::routes::codex_image::headers(&creds, &request_body);
            if let Ok(retried) = send(&attempt.url, &headers, &request_body).send().await {
                res = retried;
            }
            if let Some(id) = creds.get("connectionId").and_then(Value::as_str) {
                persist_codex_rotated(state, id, &prior, &creds, model).await;
            }
        }
    }

    let status = res.status().as_u16();
    if !(200..300).contains(&status) {
        let retry_after = res
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let text = res.text().await.unwrap_or_default();

        // The adapter may rewrite a rejected hosted request once before the
        // account is locked.
        if let Some(next) =
            crate::routes::codex_image::build_fallback_body(&request_body, status, &text)
        {
            headers = crate::routes::codex_image::headers(&creds, &next);
            match send(&attempt.url, &headers, &next).send().await {
                Ok(retried) => {
                    let s2 = retried.status().as_u16();
                    if (200..300).contains(&s2) {
                        res = retried;
                    } else {
                        let ra2 = retried
                            .headers()
                            .get("retry-after")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        let t2 = retried.text().await.unwrap_or_default();
                        return Err(codex_error_failure(s2, &t2, ra2.as_deref()));
                    }
                }
                Err(e) => {
                    let msg = error_core::format_provider_error(
                        &error_core::JsError::new(e.to_string()),
                        Some("502"),
                    );
                    return Err(ImageFailure {
                        status: 502,
                        message: msg,
                        raw_response: None,
                        resets_at_ms: None,
                    });
                }
            }
        } else {
            return Err(codex_error_failure(status, &text, retry_after.as_deref()));
        }
    }

    let connection_id = creds
        .get("connectionId")
        .and_then(Value::as_str)
        .map(String::from);

    if attempt.native {
        // Images API answered JSON (either the first call or the fallback retry).
        let payload: Value = match res.json().await {
            Ok(v) => v,
            Err(_) => {
                return Err(crate::routes::codex_image::failure(
                    502,
                    "Codex Images API returned invalid JSON.",
                ));
            }
        };
        let result = crate::routes::codex_image::native_payload(&payload)?;
        if let Some(usage) = payload
            .get("usage")
            .and_then(crate::routes::codex_image::normalize_responses_usage)
        {
            crate::services::usage_log::record_usage(
                state,
                provider,
                model,
                connection_id.as_deref(),
                api_key,
                endpoint,
                &usage,
                "success",
            );
        }
        if let Some(id) = connection_id.as_deref() {
            crate::chat::accounts::clear_breaker(state, id, model);
        }
        if wants_stream {
            return Ok(crate::routes::codex_image::native_sse_response(&result));
        }
        let output_format = body.get("output_format").and_then(Value::as_str);
        return Ok(format_image_response(&state.http, &result, binary_output, output_format).await);
    }

    // /responses answered SSE.
    if wants_stream {
        return Ok(crate::routes::codex_image::build_sse_response(
            crate::routes::codex_image::SsePipe {
                state: state.clone(),
                provider: provider.to_string(),
                model: model.to_string(),
                connection_id,
                api_key: api_key.map(String::from),
                endpoint: endpoint.map(String::from),
            },
            res,
        ));
    }

    let parsed = crate::routes::codex_image::parse_stream(res).await;
    match parsed.image_b64 {
        Some(b64) => {
            if let Some(usage) = &parsed.usage {
                crate::services::usage_log::record_usage(
                    state,
                    provider,
                    model,
                    connection_id.as_deref(),
                    api_key,
                    endpoint,
                    usage,
                    "success",
                );
            }
            if let Some(id) = connection_id.as_deref() {
                crate::chat::accounts::clear_breaker(state, id, model);
            }
            let created = chrono::Utc::now().timestamp();
            let result = json!({"created": created, "data": [{"b64_json": b64}]});
            let output_format = body.get("output_format").and_then(Value::as_str);
            Ok(format_image_response(&state.http, &result, binary_output, output_format).await)
        }
        None => {
            let message = parsed.error.map(|e| e.message).unwrap_or_else(|| {
                "Codex completed without an image. No upstream image result was provided.".into()
            });
            Err(crate::routes::codex_image::failure(502, message))
        }
    }
}

/// `handlers/imageProviders/antigravity.js` — one non-streaming
/// `v1internal:generateContent` call.
async fn antigravity_image_attempt(
    state: &Arc<AppState>,
    model: &str,
    body: &Value,
    creds: &Value,
    binary_output: bool,
) -> Result<Response, ImageFailure> {
    crate::routes::antigravity_image::attempt(state, model, body, creds, binary_output).await
}

#[allow(clippy::too_many_arguments)]
async fn single_model_image(
    state: &Arc<AppState>,
    provider: &str,
    model: &str,
    body: &Value,
    binary_output: bool,
    preferred_conn_id: Option<&str>,
    headers: &HeaderMap,
    endpoint: Option<&str>,
) -> Response {
    let wants_stream = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| accept.to_lowercase().contains("text/event-stream"));
    let api_key = api_key(headers);
    if matches!(provider, "sdwebui" | "comfyui" | "veoaifree-web") {
        if provider == "veoaifree-web" {
            let creds = Value::Null;
            if let Some(res) = executor_image_generation(state, provider, model, body, &creds).await
            {
                return match res {
                    Ok(val) => {
                        let output_format = body.get("output_format").and_then(Value::as_str);
                        format_image_response(&state.http, &val, binary_output, output_format).await
                    }
                    Err((st, msg)) => error_response(
                        StatusCode::from_u16(st).unwrap_or(StatusCode::BAD_GATEWAY),
                        &msg,
                    ),
                };
            }
        }
        let Some(kind) = image_adapter(provider) else {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!("Provider '{provider}' does not support image generation"),
            );
        };
        return match image_attempt(
            state,
            kind,
            provider,
            model,
            body,
            &Value::Null,
            binary_output,
        )
        .await
        {
            Ok(res) => res,
            Err(failure) => error_response(
                StatusCode::from_u16(failure.status).unwrap_or(StatusCode::BAD_GATEWAY),
                &failure.message,
            ),
        };
    }

    let provider_id = crate::chat::accounts::resolve_provider_id(provider);
    let mut excluded: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;

    loop {
        let selection = match crate::chat::accounts::get_provider_credentials_pinned(
            state,
            provider,
            &excluded,
            Some(model),
            Some(model),
            preferred_conn_id,
        ) {
            Ok(s) => s,
            Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
        };

        let creds = match selection {
            Some(Selection::Credentials(mut c)) => {
                let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
                    state, provider, &c, false,
                )
                .await;
                c = fresh;
                c["provider"] = json!(provider);
                c
            }
            Some(Selection::AllRateLimited(info)) => {
                let message =
                    last_error.unwrap_or(info.last_error.unwrap_or_else(|| "Unavailable".into()));
                let status = last_status.or(info.last_error_code).unwrap_or(503);
                let now = chrono::Utc::now().timestamp_millis();
                if let Ok(out) = error_core::unavailable_response(
                    status,
                    &format!("[{provider}/{model}] {message}"),
                    &info.retry_after,
                    &info.retry_after_human,
                    &[],
                    now,
                ) {
                    let mut res = (
                        StatusCode::from_u16(out.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                        Json(out.body),
                    )
                        .into_response();
                    for (name, value) in &out.headers {
                        if let (Ok(name), Ok(value)) = (
                            name.parse::<header::HeaderName>(),
                            value.parse::<header::HeaderValue>(),
                        ) {
                            res.headers_mut().insert(name, value);
                        }
                    }
                    res.headers_mut()
                        .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
                    return res;
                }
                return error_response(StatusCode::SERVICE_UNAVAILABLE, &message);
            }
            None => {
                if excluded.is_empty() {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        &format!("No credentials for provider: {provider}"),
                    );
                }
                return error_response(
                    StatusCode::from_u16(
                        last_status.unwrap_or(StatusCode::SERVICE_UNAVAILABLE.as_u16()),
                    )
                    .unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                    last_error.as_deref().unwrap_or("All accounts unavailable"),
                );
            }
        };

        let connection_id = creds
            .get("connectionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if let Some(res) = executor_image_generation(state, provider, model, body, &creds).await {
            match res {
                Ok(val) => {
                    if !connection_id.is_empty() {
                        crate::chat::accounts::clear_breaker(state, &connection_id, model);
                    }
                    let output_format = body.get("output_format").and_then(Value::as_str);
                    return format_image_response(&state.http, &val, binary_output, output_format)
                        .await;
                }
                Err((st, msg)) => {
                    let formatted = error_core::format_provider_error(
                        &error_core::JsError::new(msg),
                        Some(&st.to_string()),
                    );
                    let should_fallback = crate::chat::accounts::mark_account_unavailable(
                        state,
                        Some(&connection_id),
                        st,
                        Some(&formatted),
                        Some(&provider_id),
                        Some(model),
                        None,
                    )
                    .unwrap_or(false);
                    if should_fallback {
                        excluded.push(connection_id);
                        last_error = Some(formatted);
                        last_status = Some(st);
                        continue;
                    }
                    return error_response(
                        StatusCode::from_u16(st).unwrap_or(StatusCode::BAD_GATEWAY),
                        &formatted,
                    );
                }
            }
        }

        // Codex: skip accounts whose plan cannot generate images, without
        // locking them — they stay usable for chat (`adapter.canUseCredentials`).
        if provider_id == "codex" && !crate::routes::codex_image::can_use_credentials(&creds) {
            if !connection_id.is_empty() {
                excluded.push(connection_id);
            }
            last_error.get_or_insert_with(|| {
                "No account entitled to image generation (ChatGPT Free plans are not supported)"
                    .into()
            });
            last_status.get_or_insert(403);
            continue;
        }

        let dedicated: Option<Result<Response, ImageFailure>> = match provider_id.as_str() {
            "codex" => Some(
                codex_image_attempt(
                    state,
                    &provider_id,
                    model,
                    body,
                    &creds,
                    wants_stream,
                    binary_output,
                    api_key.as_deref(),
                    endpoint,
                )
                .await,
            ),
            "antigravity" => {
                Some(antigravity_image_attempt(state, model, body, &creds, binary_output).await)
            }
            _ => None,
        };

        let attempt_result = if let Some(result) = dedicated {
            result
        } else {
            let Some(kind) = image_adapter(provider) else {
                debug_assert!(!has_dedicated_image_attempt(&provider_id));
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Provider '{provider}' does not support image generation"),
                );
            };
            image_attempt(state, kind, provider, model, body, &creds, binary_output).await
        };

        match attempt_result {
            Ok(res) => return res,
            Err(failure) => {
                let mut resets_at_ms = failure.resets_at_ms;
                if provider_id == "antigravity"
                    && matches!(failure.status, 409 | 429)
                    && !connection_id.is_empty()
                {
                    let token = creds
                        .get("accessToken")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let psd = creds
                        .get("providerSpecificData")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    if let Some(quota_reset) = state
                        .antigravity_quota
                        .handle_error(state, &connection_id, failure.status, model, &token, &psd)
                        .await
                    {
                        resets_at_ms =
                            Some(resets_at_ms.map_or(quota_reset, |r| r.max(quota_reset)));
                    }
                    if resets_at_ms.is_some() {
                        excluded.push(connection_id);
                        last_error = Some(failure.message);
                        last_status = Some(failure.status);
                        continue;
                    }
                }

                let should_fallback = crate::chat::accounts::mark_account_unavailable(
                    state,
                    Some(&connection_id),
                    failure.status,
                    Some(&failure.message),
                    Some(&provider_id),
                    Some(model),
                    resets_at_ms,
                )
                .unwrap_or(false);

                if should_fallback {
                    excluded.push(connection_id);
                    last_error = Some(failure.message);
                    last_status = Some(failure.status);
                    continue;
                }
                return failure.raw_response.map(|r| *r).unwrap_or_else(|| {
                    error_response(
                        StatusCode::from_u16(failure.status).unwrap_or(StatusCode::BAD_GATEWAY),
                        &failure.message,
                    )
                });
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_combo_image(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    body: Value,
    combo_name: &str,
    models: Vec<String>,
    binary_output: bool,
    preferred_conn_id: Option<String>,
    endpoint: Option<&str>,
) -> Response {
    let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(json!({}));
    let combo_strategies = settings
        .get("comboStrategies")
        .cloned()
        .unwrap_or(Value::Null);
    let specific = combo_strategies
        .get(combo_name)
        .cloned()
        .unwrap_or(Value::Null);
    let strategy = specific
        .get("fallbackStrategy")
        .and_then(Value::as_str)
        .or_else(|| settings.get("comboStrategy").and_then(Value::as_str))
        .unwrap_or("fallback")
        .to_string();

    let mut cfg = crate::chat::combo::ComboConfig::new(combo_name, &strategy);
    cfg.sticky_limit = settings
        .get("comboStickyRoundRobinLimit")
        .cloned()
        .unwrap_or(json!(1));
    cfg.smart_policy = specific
        .get("smartPolicy")
        .and_then(Value::as_str)
        .unwrap_or("smart")
        .to_string();
    cfg.session_sticky = specific.get("sessionSticky").and_then(Value::as_bool) != Some(false);
    if let Some(threshold) = specific.get("confidenceThreshold").and_then(Value::as_f64) {
        cfg.confidence_threshold = threshold;
    }

    let mut combo_state = crate::chat::combo::ComboState::default();
    let now = chrono::Utc::now().timestamp_millis();
    let ordered = crate::chat::combo::order_members(&models, &body, &cfg, &mut combo_state, now);
    let last_index = ordered.len().saturating_sub(1);

    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;
    let mut earliest_retry_after: Option<String> = None;
    let mut request_scoped_result: Option<Response> = None;

    for (i, model_str) in ordered.iter().enumerate() {
        let (provider, model) = model_info(state, model_str);
        if provider.is_empty() {
            continue;
        }

        let res = single_model_image(
            state,
            &provider,
            &model,
            &body,
            binary_output,
            preferred_conn_id.as_deref(),
            headers,
            endpoint,
        )
        .await;

        let status = res.status().as_u16();
        if (200..300).contains(&status) {
            let is_last = i == last_index;
            if !is_last {
                let ct = res
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if ct.contains("application/json") {
                    let (parts, body_bytes) = res.into_parts();
                    let bytes = match axum::body::to_bytes(body_bytes, usize::MAX).await {
                        Ok(b) => b,
                        Err(_) => return Response::from_parts(parts, Body::empty()),
                    };
                    if let Ok(parsed_json) = serde_json::from_slice::<Value>(&bytes) {
                        if is_zero_content_image(&parsed_json) {
                            last_error = Some("Zero usable content".to_string());
                            last_status = Some(200);
                            continue;
                        }
                    }
                    return Response::from_parts(parts, Body::from(bytes));
                }
            }
            return res;
        }

        let retry_after = res
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if let Some(retry) = retry_after.clone() {
            let better = earliest_retry_after
                .as_ref()
                .map(|current| retry.as_str() < current.as_str())
                .unwrap_or(true);
            if better {
                earliest_retry_after = Some(retry);
            }
        }

        let (parts, body_bytes) = res.into_parts();
        let bytes = axum::body::to_bytes(body_bytes, usize::MAX)
            .await
            .unwrap_or_default();
        let error_body_text = String::from_utf8_lossy(&bytes).to_string();
        let error_text = upstream_error_message(&error_body_text, status);
        let reconstructed_res = Response::from_parts(parts, Body::from(bytes));

        let decision = config_core::error_rules::check_fallback_error(
            status,
            Some(&error_text),
            0,
            Some(&provider),
        );

        if !decision.should_fallback && !decision.request_scoped {
            return reconstructed_res;
        }

        if decision.request_scoped {
            last_error = Some(error_text);
            last_status.get_or_insert(status);
            if request_scoped_result.is_none() {
                request_scoped_result = Some(reconstructed_res);
            }
            continue;
        }

        if decision.cooldown_ms > 0 && decision.cooldown_ms <= 5_000 && matches!(status, 502..=504)
        {
            tokio::time::sleep(std::time::Duration::from_millis(
                decision.cooldown_ms as u64,
            ))
            .await;
        }

        last_error = Some(error_text);
        last_status.get_or_insert(status);
    }

    if let Some(res) = request_scoped_result {
        return res;
    }

    let all_disabled = last_error
        .as_deref()
        .is_some_and(|e| e.to_lowercase().contains("no credentials"));
    let status = if all_disabled {
        503
    } else {
        last_status.unwrap_or(503)
    };
    let msg = last_error.unwrap_or_else(|| "All combo models unavailable".into());

    if let Some(earliest) = earliest_retry_after {
        let retry_human =
            combo_core::account::format_retry_after(Some(&Value::String(earliest.clone())), now);
        if let Ok(out) = error_core::unavailable_response(
            status,
            &format!("{msg} ({retry_human})"),
            &earliest,
            &retry_human,
            &[],
            now,
        ) {
            let mut res = (
                StatusCode::from_u16(out.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                Json(out.body),
            )
                .into_response();
            for (name, value) in &out.headers {
                if let (Ok(name), Ok(value)) = (
                    name.parse::<header::HeaderName>(),
                    value.parse::<header::HeaderValue>(),
                ) {
                    res.headers_mut().insert(name, value);
                }
            }
            res.headers_mut()
                .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
            return res;
        }
    }

    error_response(
        StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
        &msg,
    )
}

async fn image_generation(
    State(state): State<Arc<AppState>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(res) = enforce_api_key(&state, &headers) {
        return res;
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    let Some(model_str) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
    else {
        return error_response(StatusCode::BAD_REQUEST, "Missing model");
    };
    if body
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .is_empty()
    {
        return error_response(StatusCode::BAD_REQUEST, "Missing required field: prompt");
    }

    let binary_output = uri
        .query()
        .is_some_and(|q| q.split('&').any(|p| p == "response_format=binary"));

    let preferred_conn_id = headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-9router-connection-id"))
        .or_else(|| headers.get("x-5router-connection-id"))
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let ctx = access_ctx(&state, &headers);
    let resolver = crate::chat::model::ModelResolver::new(&state.db);
    let combo = resolver.combo_models(&model_str);
    if let Some(res) =
        crate::key_access::enforce_provider(ctx.as_ref(), &model_str, combo.as_deref())
    {
        return res;
    }

    if let Some(models) = combo {
        return handle_combo_image(
            &state,
            &headers,
            body,
            &model_str,
            models,
            binary_output,
            preferred_conn_id,
            Some(uri.path()),
        )
        .await;
    }

    let (provider, model) = model_info(&state, &model_str);
    if provider.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Invalid model format");
    }

    single_model_image(
        &state,
        &provider,
        &model,
        &body,
        binary_output,
        preferred_conn_id.as_deref(),
        &headers,
        Some(uri.path()),
    )
    .await
}

const VOICE_PROVIDERS: &[&str] = &[
    "elevenlabs",
    "deepgram",
    "inworld",
    "edge-tts",
    "local-device",
];

/// The source's own 400 body: `{error:{message,type}}`, no `code`.
fn plain_error(status: u16, message: &str, err_type: &str) -> Response {
    with_cors(
        (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
            Json(json!({"error": {"message": message, "type": err_type}})),
        )
            .into_response(),
    )
}

async fn voices(State(state): State<Arc<AppState>>, Query(q): Query<AssetQuery>) -> Response {
    let lang = q.lang.as_deref().filter(|l| !l.is_empty());
    let Some(provider) = q.provider.clone().filter(|p| !p.is_empty()) else {
        return plain_error(
            400,
            &format!("provider must be one of: {}", VOICE_PROVIDERS.join(", ")),
            "invalid_request_error",
        );
    };
    if !VOICE_PROVIDERS.contains(&provider.as_str()) {
        return plain_error(
            400,
            &format!("provider must be one of: {}", VOICE_PROVIDERS.join(", ")),
            "invalid_request_error",
        );
    }

    let data = if matches!(provider.as_str(), "edge-tts" | "local-device") {
        match crate::routes::media::list_voices(&state, &provider, lang).await {
            Ok(v) => v,
            Err(message) => return plain_error(502, &message, "server_error"),
        }
    } else {
        // The dedicated routes are self-fetched by the source, so their error
        // status and `{error}` string pass through (`route.js:29-40`).
        let (status, body) = crate::routes::media::voices_api(&state, &provider, lang).await;
        if status != 200 || body.get("error").is_some() {
            let message = body
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("Upstream {status}"));
            return plain_error(status, &message, "server_error");
        }
        body
    };

    let raw_voices: Vec<Value> = match lang {
        Some(_) => data
            .get("voices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        None => data
            .get("byLang")
            .and_then(Value::as_object)
            .map(|by_lang| {
                by_lang
                    .values()
                    .filter_map(|l| l.get("voices").and_then(Value::as_array))
                    .flatten()
                    .cloned()
                    .collect()
            })
            .unwrap_or_default(),
    };
    let alias = provider_registry::ui::provider_alias(&provider);
    let data_out: Vec<Value> = raw_voices
        .iter()
        .map(|v| {
            let id = v.get("id").and_then(Value::as_str).unwrap_or("");
            json!({
                "id": v.get("id").cloned().unwrap_or(Value::Null),
                "name": v.get("name").cloned().unwrap_or(Value::Null),
                "lang": v.get("lang").cloned().unwrap_or(json!("")),
                "gender": v.get("gender").cloned().unwrap_or(json!("")),
                "model": format!("{alias}/{id}"),
            })
        })
        .collect();
    with_cors(Json(json!({ "object": "list", "data": data_out })).into_response())
}

#[derive(serde::Deserialize, Default)]
struct AssetQuery {
    provider: Option<String>,
    #[allow(dead_code)]
    lang: Option<String>,
}

/// `GET /v1beta/models` — the Gemini-shaped list, byte-shaped like
/// `src/app/api/v1beta/models/route.js`: every registry entry (no `kind`
/// filter), keyed `models/{provider-or-alias}/{id}`, plus a bare `models/{id}`
/// alias for the gemini table.
async fn gemini_models(State(state): State<Arc<AppState>>) -> Response {
    let mut models: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut add = |name: String, display: &str, description: String, methods: Value| {
        if seen.iter().any(|s| s == &name) {
            return;
        }
        seen.push(name.clone());
        models.push(json!({
            "name": name,
            "displayName": display,
            "description": description,
            "supportedGenerationMethods": methods,
            "inputTokenLimit": 128_000,
            "outputTokenLimit": 8_192,
        }));
    };
    for id in provider_registry::ids() {
        let alias = provider_models_core::provider_id_to_alias(id);
        let key = if provider_registry::models_for(&alias).is_some() {
            alias
        } else if provider_registry::models_for(id).is_some() {
            id.to_string()
        } else {
            continue;
        };
        let Some(list) = provider_registry::models_for(&key).and_then(|v| v.as_array().cloned())
        else {
            continue;
        };
        for entry in list {
            let Some(model_id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let display = entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(model_id)
                .to_string();
            add(
                format!("models/{key}/{model_id}"),
                &display,
                format!("{key} model: {display}"),
                json!(["generateContent"]),
            );
            if key == "gemini" {
                add(
                    format!("models/{model_id}"),
                    &display,
                    format!("Gemini model: {display}"),
                    json!(["generateContent", "streamGenerateContent"]),
                );
            }
        }
    }
    let _ = &state;
    with_cors(Json(json!({ "models": models })).into_response())
}

/// `POST /v1/api/chat` — the Ollama-compatible alias of the chat endpoint.
async fn ollama_chat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    // `transformToOllama` consumes OpenAI SSE, emitting JSON Lines. It always
    // forces the internal lane to stream — even if an Ollama caller omitted
    // `stream` — then turns each delta into the Ollama shape.
    let mut chat_body = body.clone();
    let model = chat_body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .unwrap_or("llama3.2")
        .to_string();
    chat_body["model"] = json!(model);
    chat_body["stream"] = json!(true);
    let res = crate::routes::chat::chat_with_endpoint(
        state,
        headers,
        Bytes::from(serde_json::to_vec(&chat_body).unwrap_or_default()),
        "/v1/api/chat",
    )
    .await;
    transform_openai_sse_to_ollama(res, &model)
}

/// Rust equivalent of `open-sse/utils/ollamaTransform.js`.
fn transform_openai_sse_to_ollama(response: Response, model: &str) -> Response {
    if !response.status().is_success() {
        return with_cors(response);
    }
    let (parts, body) = response.into_parts();
    let model = model.to_string();
    let stream = async_stream::stream! {
        let mut buffer = String::new();
        let mut tools: std::collections::BTreeMap<i64, (String, String)> = Default::default();
        let mut sent_done = false;
        let mut upstream = body.into_data_stream();
        while let Some(chunk) = upstream.next().await {
            let Ok(chunk) = chunk else { break };
            buffer.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(end) = buffer.find('\n') {
                let line = buffer[..end].trim_end_matches('\r').to_string();
                buffer.drain(..=end);
                let Some(data) = line.strip_prefix("data:").map(str::trim) else { continue };
                if data == "[DONE]" {
                    if !sent_done {
                        yield Ok::<Bytes, std::convert::Infallible>(ollama_done(&model, None));
                        sent_done = true;
                    }
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(data) else { continue };
                let Some(choice) = value.pointer("/choices/0") else { continue };
                let delta = choice.get("delta").unwrap_or(&Value::Null);
                if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let index = call.get("index").and_then(Value::as_i64).unwrap_or(0);
                        let entry = tools.entry(index).or_default();
                        if let Some(id) = call.get("id").and_then(Value::as_str) { entry.0 = id.into(); }
                        if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) { entry.0.push_str(name); }
                        if let Some(args) = call.pointer("/function/arguments").and_then(Value::as_str) { entry.1.push_str(args); }
                    }
                }
                if let Some(content) = delta.get("content").and_then(Value::as_str).filter(|c| !c.is_empty()) {
                    yield Ok::<Bytes, std::convert::Infallible>(Bytes::from(json!({
                        "model": model, "message": {"role": "assistant", "content": content}, "done": false
                    }).to_string() + "\n"));
                }
                let finish = choice.get("finish_reason").and_then(Value::as_str);
                if matches!(finish, Some("tool_calls") | Some("stop")) && !sent_done {
                    if !tools.is_empty() {
                        let tool_calls: Vec<Value> = tools.values().map(|(name, args)| json!({
                            "function": {"name": name, "arguments": serde_json::from_str::<Value>(args).unwrap_or_else(|_| json!({}))}
                        })).collect();
                        yield Ok::<Bytes, std::convert::Infallible>(Bytes::from(json!({
                            "model": model,
                            "message": {"role": "assistant", "content": "", "tool_calls": tool_calls},
                            "done": true
                        }).to_string() + "\n"));
                    } else if finish == Some("stop") {
                        yield Ok::<Bytes, std::convert::Infallible>(ollama_done(&model, None));
                    }
                    sent_done = true;
                }
            }
        }
        // JS emits a terminal object from TransformStream.flush, too.
        if !sent_done {
            yield Ok::<Bytes, std::convert::Infallible>(ollama_done(&model, None));
        }
    };
    let mut res = Response::from_parts(parts, Body::from_stream(stream));
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/x-ndjson".parse().unwrap(),
    );
    with_cors(res)
}

fn ollama_done(model: &str, _tools: Option<Value>) -> Bytes {
    Bytes::from(
        json!({"model": model, "message": {"role": "assistant", "content": ""}, "done": true})
            .to_string()
            + "\n",
    )
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub use self::test_seams::test_embedding_headers;

#[cfg(any(test, feature = "test-hooks"))]
mod test_seams {
    use super::*;

    pub fn test_embedding_headers(
        github: bool,
        provider: &str,
        creds: &Value,
    ) -> Vec<(String, String)> {
        let kind = if github {
            EmbedKind::Github
        } else {
            EmbedKind::OpenAi
        };
        embedding_headers(kind, provider, creds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_response_maps_types_and_codes_matching_upstream() {
        let (t, c) = error_info(400);
        assert_eq!((t, c), ("invalid_request_error", "bad_request"));
        let (t, c) = error_info(401);
        assert_eq!((t, c), ("authentication_error", "invalid_api_key"));
        let (t, c) = error_info(404);
        assert_eq!((t, c), ("invalid_request_error", "model_not_found"));
        let (t, c) = error_info(429);
        assert_eq!((t, c), ("rate_limit_error", "rate_limit_exceeded"));
        let (t, c) = error_info(502);
        assert_eq!((t, c), ("server_error", "bad_gateway"));
    }

    #[test]
    fn api_key_accepts_both_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer sk-1".parse().unwrap());
        assert_eq!(api_key(&headers).as_deref(), Some("sk-1"));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "sk-2".parse().unwrap());
        assert_eq!(api_key(&headers).as_deref(), Some("sk-2"));
        assert_eq!(api_key(&HeaderMap::new()), None);
    }

    #[tokio::test]
    async fn media_routes_validate_required_fields_matching_source() {
        use axum::http::Request;
        use tower::ServiceExt;
        let state = crate::test_support::state();
        // Insert an active API key for testing
        let key_row = db_repos::api_keys::create_api_key(
            &state.db,
            "test",
            "test-machine",
            &db_repos::new_id(),
            "api-key-secret",
            &chrono::Utc::now().to_rfc3339(),
        )
        .unwrap();
        let auth_hdr = format!(
            "Bearer {}",
            key_row.get("key").and_then(Value::as_str).unwrap()
        );
        let app = router().with_state(state);

        // 1. Embeddings missing input
        let req = Request::builder()
            .uri("/v1/embeddings")
            .method("POST")
            .header("content-type", "application/json")
            .header("authorization", &auth_hdr)
            .body(Body::from(r#"{"model": "openai/text-embedding-3-small"}"#))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let err: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(err["error"]["message"], "Missing required field: input");

        // 2. Search missing provider/model
        let req = Request::builder()
            .uri("/v1/search")
            .method("POST")
            .header("content-type", "application/json")
            .header("authorization", &auth_hdr)
            .body(Body::from(r#"{"query": "hello"}"#))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let err: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            err["error"]["message"],
            "Missing required field: provider (or model)"
        );

        // 3. Search missing query
        let req = Request::builder()
            .uri("/v1/search")
            .method("POST")
            .header("content-type", "application/json")
            .header("authorization", &auth_hdr)
            .body(Body::from(r#"{"provider": "tavily"}"#))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let err: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(err["error"]["message"], "Missing required field: query");

        // 4. Transcriptions missing file part
        let raw =
            b"--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n--B--\r\n";
        let req = Request::builder()
            .uri("/v1/audio/transcriptions")
            .method("POST")
            .header("content-type", "multipart/form-data; boundary=B")
            .header("authorization", &auth_hdr)
            .body(Body::from(raw.to_vec()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let err: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(err["error"]["message"], "Missing required field: file");
    }
    #[test]
    fn multipart_field_reads_only_the_named_part() {
        let body = b"--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ngpt-4o-mini\r\n--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\r\nBIN\r\n--B--\r\n";
        let form =
            super::super::stt::multipart::parse("multipart/form-data; boundary=B", body).unwrap();
        assert_eq!(form.text("model").as_deref(), Some("gpt-4o-mini"));
        assert_eq!(form.text("nope"), None);
    }

    #[tokio::test]
    async fn ssrf_safe_url_blocks_loopback_and_metadata() {
        assert!(!ssrf_safe_url("http://127.0.0.1:8080/status").await);
        assert!(!ssrf_safe_url("http://169.254.169.254/latest/meta-data").await);
        assert!(!ssrf_safe_url("not-a-url").await);
    }

    #[test]
    fn collect_image_strings_reads_both_arrays_and_single() {
        assert_eq!(
            collect_image_strings(&json!({
                "images": ["https://a.example/1.png", ""],
                "image": "https://a.example/2.png"
            })),
            vec!["https://a.example/1.png", "https://a.example/2.png"]
        );
    }

    #[test]
    fn image_providers_cover_every_oracle_adapter() {
        let oracle_providers = [
            "openai",
            "minimax",
            "openrouter",
            "recraft",
            "vercel-ai-gateway",
            "xai",
            "sensenova",
            "sensenova-intl",
            "gemini",
            "codex",
            "sdwebui",
            "comfyui",
            "huggingface",
            "nanobanana",
            "antigravity",
            "fal-ai",
            "stability-ai",
            "black-forest-labs",
            "runwayml",
            "cloudflare-ai",
            "muse-web",
            "chatgpt-web",
            "gemini-web",
            "grok-web",
            "veoaifree-web",
            "uc-web",
        ];
        let executor_backed = [
            "muse-web",
            "chatgpt-web",
            "gemini-web",
            "grok-web",
            "veoaifree-web",
            "uc-web",
        ];
        for p in oracle_providers {
            let ok = image_adapter(p).is_some()
                || has_dedicated_image_attempt(p)
                || executor_backed.contains(&p);
            assert!(ok, "missing image adapter coverage for {p}");
        }
    }

    #[tokio::test]
    async fn codex_free_plan_skips_without_locking_db() {
        use axum::http::Request;
        use tower::ServiceExt;

        let state = crate::test_support::state();
        let conn = db_repos::connections::create_provider_connection(
            &state.db,
            &json!({
                "provider": "codex",
                "authType": "oauth",
                "accessToken": "tok-free",
                "name": "free-codex",
                "providerSpecificData": {"chatgptPlanType": "free"},
                "testStatus": "active",
            }),
            &db_repos::now_iso(),
        )
        .unwrap();
        let conn_id = conn["id"].as_str().unwrap().to_string();

        let key_row = db_repos::api_keys::create_api_key(
            &state.db,
            "test",
            "test-machine",
            &db_repos::new_id(),
            "api-key-secret",
            &db_repos::now_iso(),
        )
        .unwrap();
        let auth_hdr = format!("Bearer {}", key_row["key"].as_str().unwrap());
        let app = router().with_state(state.clone());

        let req = Request::builder()
            .uri("/v1/images/generations")
            .method("POST")
            .header("content-type", "application/json")
            .header("authorization", &auth_hdr)
            .body(Body::from(
                r#"{"model": "codex/gpt-image-2", "prompt": "a cat"}"#,
            ))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let err: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            err["error"]["message"],
            "No account entitled to image generation (ChatGPT Free plans are not supported)"
        );

        let stored = db_repos::connections::get_provider_connection_by_id(&state.db, &conn_id)
            .unwrap()
            .unwrap();
        assert_eq!(stored["testStatus"], json!("active"));
        assert!(stored.get("modelLock_gpt-image-2").is_none());
    }
}
