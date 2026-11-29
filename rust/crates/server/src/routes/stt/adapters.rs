//! The STT transport adapters — the port of `open-sse/handlers/sttCore.js`.
//!
//! Dispatch is by `sttConfig.format`, with an explicit transport marker (a
//! custom model) winning over the registry marker and the format default. Each
//! adapter receives the parsed [`Form`], the provider's `sttConfig`, and the
//! selected credential; a missing credential is a 401 before any upstream call.

use std::sync::Arc;

use axum::http::header;
use serde_json::{json, Value};

use super::multipart::{FilePart, Form};
use super::{AdapterError, SttResponse};
use crate::state::AppState;

/// `buildAuthHeaders(cfg, token)` (`sttCore.js:23`) — the auth header name is
/// config-driven, not a default. `token` is `null` for a no-auth provider.
pub fn auth_headers(auth_header: &str, token: Option<&str>) -> Vec<(String, String)> {
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return Vec::new();
    };
    let header = match auth_header {
        "token" => ("Authorization".into(), format!("Token {token}")),
        "x-api-key" => ("x-api-key".into(), token.to_string()),
        "xi-api-key" => ("xi-api-key".into(), token.to_string()),
        "key" => ("x-goog-api-key".into(), token.to_string()),
        // "bearer" and anything unknown default to Bearer.
        _ => ("Authorization".into(), format!("Bearer {token}")),
    };
    vec![header]
}

/// `resolveAudioContentType(file)` — a browser-provided MIME is kept; otherwise
/// the filename extension maps to an audio MIME.
pub fn resolve_audio_content_type(part: &FilePart) -> String {
    let t = part.content_type.to_ascii_lowercase();
    if t.starts_with("audio/") {
        return t;
    }
    let ext = part
        .filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let map = [
        ("mp3", "audio/mpeg"),
        ("mp4", "audio/mp4"),
        ("m4a", "audio/mp4"),
        ("wav", "audio/wav"),
        ("ogg", "audio/ogg"),
        ("flac", "audio/flac"),
        ("webm", "audio/webm"),
        ("aac", "audio/aac"),
        ("opus", "audio/opus"),
    ];
    map.iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, m)| m.to_string())
        .unwrap_or_else(|| "application/octet-stream".to_string())
}

/// The dispatch inputs, shared by every adapter.
pub struct Request<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub form: Form,
    pub config: &'a Value,
    pub transport: Option<&'a str>,
    pub creds: Option<&'a Value>,
    pub signal: Option<&'a ()>,
}

/// `handleSttCore` — run the configured transport and return a response or an
/// error pair.
pub async fn run(state: &Arc<AppState>, req: Request<'_>) -> Result<SttResponse, AdapterError> {
    let provider = req.provider;
    let model = req.model;
    let form = req.form;
    let config = req.config;
    let transport = req.transport;

    let Some(file) = form.file("file") else {
        return Err((400, "Missing required field: file".into()));
    };
    let _ = file;
    let _ = state;

    let auth_type = config
        .get("authType")
        .and_then(Value::as_str)
        .unwrap_or("none");
    let token = if auth_type == "none" {
        None
    } else {
        req.creds
            .and_then(|c| c.get("apiKey").or_else(|| c.get("accessToken")))
            .and_then(Value::as_str)
    };
    if auth_type != "none" && token.is_none() {
        return Err((401, format!("No credentials for STT provider: {provider}")));
    }

    let auth_header = config
        .get("authHeader")
        .and_then(Value::as_str)
        .unwrap_or("bearer");

    // An explicit caller marker wins over the registry marker; with neither, the
    // provider's `sttConfig.format` applies.
    let marker = transport.unwrap_or_else(|| {
        config
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("openai")
    });

    // Per-connection endpoint override (`sttCore.js:96`): a registry baseUrl is
    // right for a named cloud service but useless for a self-hosted one whose
    // address only the operator knows. Absent unless the connection sets it, so
    // cloud providers are untouched.
    let override_url = req
        .creds
        .and_then(|c| c.pointer("/providerSpecificData/baseUrl"))
        .and_then(Value::as_str)
        .map(|s| s.trim_end_matches('/').to_string());
    let base_url = override_url
        .or_else(|| {
            config
                .get("baseUrl")
                .and_then(Value::as_str)
                .map(|s| s.trim_end_matches('/').to_string())
                .or_else(|| provider_registry::base_url(provider))
        })
        .ok_or_else(|| (400, format!("Provider '{provider}' does not support STT")))?;

    match marker {
        "deepgram" => deepgram(base_url, &form, file, marker, token, auth_header).await,
        "assemblyai" => assemblyai(base_url, &form, file, model, token, auth_header).await,
        "nvidia-asr" => nvidia(base_url, file, model, token, auth_header).await,
        "huggingface-asr" => huggingface(base_url, model, file, token, auth_header).await,
        "gemini-stt" => gemini(base_url, &form, file, model, token).await,
        "elevenlabs-stt" => {
            elevenlabs(base_url, &form, file, model, token, auth_header, config).await
        }
        "codex-transcribe" => super::codex::run(&form, req.creds, token, auth_header).await,
        "gemini-live" => super::gemini_live::run(&base_url, &form, file, model, token).await,
        _ => openai_compatible(base_url, &form, file, model, token, auth_header).await,
    }
}

/// `transcribeOpenAICompatible` — re-post the multipart body, forwarding only the
/// fields an OpenAI Whisper-compatible API documents.
async fn openai_compatible(
    base_url: String,
    form: &Form,
    file: &FilePart,
    model: &str,
    token: Option<&str>,
    auth_header: &str,
) -> Result<SttResponse, AdapterError> {
    let mut parts: Vec<(String, Option<String>, String, Vec<u8>)> = Vec::new();
    parts.push((
        "file".into(),
        Some(if file.filename.is_empty() {
            "audio.wav".into()
        } else {
            file.filename.clone()
        }),
        resolve_audio_content_type(file),
        file.bytes.clone(),
    ));
    parts.push((
        "model".into(),
        None,
        String::new(),
        model.as_bytes().to_vec(),
    ));
    for key in ["language", "prompt", "response_format", "temperature"] {
        if let Some(v) = form.text(key).filter(|v| !v.is_empty()) {
            parts.push((key.into(), None, String::new(), v.into_bytes()));
        }
    }
    let body = build_multipart(&parts);
    let client = reqwest::Client::new();
    let mut builder = client
        .post(&base_url)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(body);
    for (k, v) in auth_headers(auth_header, token) {
        builder = builder.header(&k, v);
    }
    let res = builder.send().await.map_err(|e| (502, e.to_string()))?;
    let status = res.status().as_u16();
    let ct = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let bytes = res.bytes().await.map_err(|e| (502, e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(upstream_error(status, &bytes));
    }
    Ok(SttResponse {
        status,
        content_type: ct,
        body: bytes.to_vec(),
    })
}

/// `transcribeDeepgram` — raw binary POST with query params.
async fn deepgram(
    base_url: String,
    form: &Form,
    file: &FilePart,
    _marker: &str,
    token: Option<&str>,
    auth_header: &str,
) -> Result<SttResponse, AdapterError> {
    let model = form.text("model").unwrap_or_default();
    let query = {
        let mut query = form_urlencoded::Serializer::new(String::new());
        query.append_pair("model", &model);
        query.append_pair("smart_format", "true");
        query.append_pair("punctuate", "true");
        match form.text("language") {
            Some(lang) if !lang.trim().is_empty() => {
                query.append_pair("language", lang.trim());
            }
            _ => {
                query.append_pair("detect_language", "true");
            }
        }
        query.finish()
    };
    let url = format!("{base_url}?{query}");
    let client = reqwest::Client::new();
    let mut builder = client
        .post(&url)
        .header(header::CONTENT_TYPE, resolve_audio_content_type(file))
        .body(file.bytes.clone());
    for (k, v) in auth_headers(auth_header, token) {
        builder = builder.header(&k, v);
    }
    let res = builder.send().await.map_err(|e| (502, e.to_string()))?;
    let status = res.status().as_u16();
    let bytes = res.bytes().await.map_err(|e| (502, e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(upstream_error(status, &bytes));
    }
    let data: Value =
        serde_json::from_slice(&bytes).map_err(|_| (502, "Invalid upstream response".into()))?;
    let text = data
        .pointer("/results/channels/0/alternatives/0/transcript")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(SttResponse::json(json!({"text": text})))
}

/// `transcribeAssemblyAI` — upload → submit → poll (max 120s).
async fn assemblyai(
    base_url: String,
    _form: &Form,
    file: &FilePart,
    model: &str,
    token: Option<&str>,
    auth_header: &str,
) -> Result<SttResponse, AdapterError> {
    let client = reqwest::Client::new();
    let auth = auth_headers(auth_header, token);

    let up = {
        let mut builder = client
            .post("https://api.assemblyai.com/v2/upload")
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(file.bytes.clone());
        for (k, v) in &auth {
            builder = builder.header(k, v);
        }
        builder.send().await.map_err(|e| (502, e.to_string()))?
    };
    let up_status = up.status().as_u16();
    let up_bytes = up.bytes().await.map_err(|e| (502, e.to_string()))?;
    if !(200..300).contains(&up_status) {
        return Err(upstream_error(up_status, &up_bytes));
    }
    let upload_url = serde_json::from_slice::<Value>(&up_bytes)
        .ok()
        .and_then(|v| {
            v.get("upload_url")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .ok_or_else(|| (502, "Invalid upload response".into()))?;

    let sub = {
        let mut builder = client.post(&base_url).json(&json!({
            "audio_url": upload_url,
            "speech_models": [model],
            "language_detection": true,
        }));
        for (k, v) in &auth {
            builder = builder.header(k, v);
        }
        builder.send().await.map_err(|e| (502, e.to_string()))?
    };
    let sub_status = sub.status().as_u16();
    let sub_bytes = sub.bytes().await.map_err(|e| (502, e.to_string()))?;
    if !(200..300).contains(&sub_status) {
        return Err(upstream_error(sub_status, &sub_bytes));
    }
    let id = serde_json::from_slice::<Value>(&sub_bytes)
        .ok()
        .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_string))
        .ok_or_else(|| (502, "Invalid transcription submission".into()))?;

    let start = std::time::Instant::now();
    loop {
        if start.elapsed() > std::time::Duration::from_secs(120) {
            return Err((504, "AssemblyAI timeout after 120s".into()));
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let poll = {
            let mut builder = client.get(format!("{base_url}/{id}"));
            for (k, v) in &auth {
                builder = builder.header(k, v);
            }
            builder.send().await
        };
        let Ok(res) = poll else {
            continue;
        };
        let Ok(bytes) = res.bytes().await else {
            continue;
        };
        let Ok(data) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        match data.get("status").and_then(Value::as_str) {
            Some("completed") => {
                let text = data.get("text").and_then(Value::as_str).unwrap_or("");
                return Ok(SttResponse::json(json!({"text": text})));
            }
            Some("error") => {
                let message = data
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("AssemblyAI failed");
                return Err((500, message.to_string()));
            }
            _ => {}
        }
    }
}

/// `transcribeNvidia` — multipart, normalize.
async fn nvidia(
    base_url: String,
    file: &FilePart,
    model: &str,
    token: Option<&str>,
    auth_header: &str,
) -> Result<SttResponse, AdapterError> {
    let mut parts: Vec<(String, Option<String>, String, Vec<u8>)> = Vec::new();
    parts.push((
        "file".into(),
        Some(if file.filename.is_empty() {
            "audio.wav".into()
        } else {
            file.filename.clone()
        }),
        resolve_audio_content_type(file),
        file.bytes.clone(),
    ));
    parts.push((
        "model".into(),
        None,
        String::new(),
        model.as_bytes().to_vec(),
    ));
    let body = build_multipart(&parts);
    let client = reqwest::Client::new();
    let mut builder = client
        .post(&base_url)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(body);
    for (k, v) in auth_headers(auth_header, token) {
        builder = builder.header(&k, v);
    }
    let res = builder.send().await.map_err(|e| (502, e.to_string()))?;
    let status = res.status().as_u16();
    let bytes = res.bytes().await.map_err(|e| (502, e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(upstream_error(status, &bytes));
    }
    let data: Value =
        serde_json::from_slice(&bytes).map_err(|_| (502, "Invalid upstream response".into()))?;
    let text = data
        .get("text")
        .or_else(|| data.get("transcript"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(SttResponse::json(json!({"text": text})))
}

/// `transcribeHuggingFace` — raw binary to `{baseUrl}/{model_id}`, with the
/// model id SSRF-guarded.
async fn huggingface(
    base_url: String,
    model: &str,
    file: &FilePart,
    token: Option<&str>,
    auth_header: &str,
) -> Result<SttResponse, AdapterError> {
    if model.contains("..") || model.contains("//") {
        return Err((400, "Invalid model ID".into()));
    }
    let url = format!("{base_url}/{model}");
    let client = reqwest::Client::new();
    let mut builder = client
        .post(&url)
        .header(header::CONTENT_TYPE, resolve_audio_content_type(file))
        .body(file.bytes.clone());
    for (k, v) in auth_headers(auth_header, token) {
        builder = builder.header(&k, v);
    }
    let res = builder.send().await.map_err(|e| (502, e.to_string()))?;
    let status = res.status().as_u16();
    let bytes = res.bytes().await.map_err(|e| (502, e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(upstream_error(status, &bytes));
    }
    let data: Value =
        serde_json::from_slice(&bytes).map_err(|_| (502, "Invalid upstream response".into()))?;
    let text = data
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(SttResponse::json(json!({"text": text})))
}

/// `transcribeGemini` — `generateContent` with inline audio + transcription
/// prompt.
async fn gemini(
    base_url: String,
    form: &Form,
    file: &FilePart,
    model: &str,
    token: Option<&str>,
) -> Result<SttResponse, AdapterError> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&file.bytes);
    let mime = resolve_audio_content_type(file);
    let lang = form.text("language");
    let user_prompt = form.text("prompt");
    let mut prompt_text = user_prompt
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| {
            "Generate a transcript of the speech. Return only the transcribed text, no commentary."
                .into()
        });
    if let Some(lang) = lang.filter(|l| !l.trim().is_empty()) {
        let lang = lang.trim();
        prompt_text.push_str(&format!(" Language: {lang}."));
    }
    let token = token.unwrap_or_default();
    let url = format!("{base_url}/{model}:generateContent?key={token}");
    let client = reqwest::Client::new();
    let body = json!({
        "contents": [{
            "parts": [
                {"text": prompt_text},
                {"inline_data": {"mime_type": mime, "data": b64}}
            ]
        }]
    });
    let res = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| (502, e.to_string()))?;
    let status = res.status().as_u16();
    let bytes = res.bytes().await.map_err(|e| (502, e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(upstream_error(status, &bytes));
    }
    let data: Value =
        serde_json::from_slice(&bytes).map_err(|_| (502, "Invalid upstream response".into()))?;
    let text = data
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    Ok(SttResponse::json(json!({"text": text})))
}

/// `transcribeElevenLabs` — the Scribe multipart lane with response-format
/// handling (`srt`/`vtt`/`verbose_json`/`text`).
async fn elevenlabs(
    base_url: String,
    form: &Form,
    file: &FilePart,
    model: &str,
    token: Option<&str>,
    auth_header: &str,
    config: &Value,
) -> Result<SttResponse, AdapterError> {
    let mut parts: Vec<(String, Option<String>, String, Vec<u8>)> = Vec::new();
    parts.push((
        "file".into(),
        Some(if file.filename.is_empty() {
            "audio.wav".into()
        } else {
            file.filename.clone()
        }),
        resolve_audio_content_type(file),
        file.bytes.clone(),
    ));
    parts.push((
        "model_id".into(),
        None,
        String::new(),
        model.as_bytes().to_vec(),
    ));

    let get = |k: &str| {
        form.text(k)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };

    let language = get("language");
    if !language.is_empty() {
        parts.push((
            "language_code".into(),
            None,
            String::new(),
            language.into_bytes(),
        ));
    }
    let granularity = get("timestamps_granularity");
    if ["word", "character", "none"].contains(&granularity.as_str()) {
        parts.push((
            "timestamps_granularity".into(),
            None,
            String::new(),
            granularity.into_bytes(),
        ));
    }
    if get("tag_audio_events") == "true" {
        parts.push((
            "tag_audio_events".into(),
            None,
            String::new(),
            b"true".to_vec(),
        ));
    }
    let num_speakers = get("num_speakers").parse::<i64>().ok();
    if get("diarize") == "true" {
        parts.push(("diarize".into(), None, String::new(), b"true".to_vec()));
    } else if let Some(num) = num_speakers.filter(|n| (1..=32).contains(n)) {
        parts.push((
            "num_speakers".into(),
            None,
            String::new(),
            num.to_string().into_bytes(),
        ));
    }

    let fmt = if get("response_format").is_empty() {
        "json".to_string()
    } else {
        get("response_format").to_ascii_lowercase()
    };
    let formats = config
        .get("responseFormats")
        .cloned()
        .unwrap_or(Value::Null);
    let raw_format = match fmt.as_str() {
        "srt" => formats
            .get("subtitles")
            .and_then(Value::as_str)
            .map(str::to_string),
        "vtt" => formats
            .get("captions")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    };
    let extra_format = raw_format.clone().or_else(|| {
        if fmt == "verbose_json" {
            formats
                .get("segments")
                .and_then(Value::as_str)
                .map(str::to_string)
        } else {
            None
        }
    });
    if let Some(extra) = &extra_format {
        parts.push((
            "additional_formats".into(),
            None,
            String::new(),
            json!([{"format": extra}]).to_string().into_bytes(),
        ));
    }

    let body = build_multipart(&parts);
    let client = reqwest::Client::new();
    let mut builder = client
        .post(&base_url)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(body);
    for (k, v) in auth_headers(auth_header, token) {
        builder = builder.header(&k, v);
    }
    let res = builder.send().await.map_err(|e| (502, e.to_string()))?;
    let status = res.status().as_u16();
    let bytes = res.bytes().await.map_err(|e| (502, e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(upstream_error(status, &bytes));
    }
    let data: Value =
        serde_json::from_slice(&bytes).map_err(|_| (502, "Invalid upstream response".into()))?;
    let text = data
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let segments = extract_additional_format(&data, extra_format.as_deref());

    if raw_format.is_some() {
        let out = segments
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or(text);
        return Ok(SttResponse::text(out));
    }
    if fmt == "verbose_json" {
        let mut out = json!({
            "text": text,
            "language": data.get("language_code").cloned().unwrap_or(Value::Null),
        });
        if let Some(lp) = data.get("language_probability") {
            if !lp.is_null() {
                out["language_probability"] = lp.clone();
            }
        }
        if let Some(words) = data.get("words") {
            if let Some(arr) = words.as_array() {
                out["words"] = Value::Array(arr.clone());
            }
        }
        if let Some(n) = data.get("num_speakers") {
            if !n.is_null() {
                out["num_speakers"] = n.clone();
            }
        }
        if let Some(seg) = segments {
            out["segments"] = seg;
        }
        return Ok(SttResponse::json(out));
    }
    if fmt == "text" {
        return Ok(SttResponse::text(text));
    }
    Ok(SttResponse::json(json!({"text": text})))
}

/// `extractAdditionalFormat` — the requested render from `additional_formats[]`;
/// a seg_json render arrives as a JSON *string*.
fn extract_additional_format(data: &Value, format: Option<&str>) -> Option<Value> {
    let format = format?;
    let arr = data.get("additional_formats")?.as_array()?;
    let entry = arr
        .iter()
        .find(|f| f.get("format").and_then(Value::as_str) == Some(format))?;
    let content = entry.get("content")?;
    let content_str = content.as_str()?;
    if format != "seg_json" {
        return Some(Value::String(content_str.to_string()));
    }
    serde_json::from_str(content_str).ok()
}

/// `upstreamError(res)` — parse the provider error envelope, fall back to raw
/// text.
fn upstream_error(status: u16, bytes: &[u8]) -> AdapterError {
    let txt = String::from_utf8_lossy(bytes);
    let msg = serde_json::from_str::<Value>(&txt)
        .ok()
        .and_then(|j| {
            j.pointer("/error/message")
                .or_else(|| j.get("error"))
                .or_else(|| j.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| {
            if txt.trim().is_empty() {
                format!("Upstream error ({status})")
            } else {
                txt.trim().to_string()
            }
        });
    (status, msg)
}

/// A multipart boundary that is extremely unlikely to appear in audio bytes.
const BOUNDARY: &str = "----5routerSttBoundary4b4f";

/// Build a multipart body from ordered parts: `(name, filename, content_type,
/// bytes)`. A `None` filename renders a plain text field.
fn build_multipart(parts: &[(String, Option<String>, String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, filename, ctype, content) in parts {
        out.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
        match filename {
            Some(f) => out.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{f}\"\r\nContent-Type: {ctype}\r\n\r\n")
                    .as_bytes(),
            ),
            None => out.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
            ),
        }
        out.extend_from_slice(content);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_header_maps_every_scheme() {
        assert_eq!(
            auth_headers("token", Some("t")),
            vec![("Authorization".to_string(), "Token t".to_string())]
        );
        assert_eq!(
            auth_headers("x-api-key", Some("t")),
            vec![("x-api-key".to_string(), "t".to_string())]
        );
        assert_eq!(
            auth_headers("xi-api-key", Some("t")),
            vec![("xi-api-key".to_string(), "t".to_string())]
        );
        assert_eq!(
            auth_headers("key", Some("t")),
            vec![("x-goog-api-key".to_string(), "t".to_string())]
        );
        assert_eq!(
            auth_headers("bearer", Some("t")),
            vec![("Authorization".to_string(), "Bearer t".to_string())]
        );
        // Unknown scheme defaults to bearer.
        assert_eq!(
            auth_headers("weird", Some("t")),
            auth_headers("bearer", Some("t"))
        );
        // A missing token yields no header at all.
        assert!(auth_headers("bearer", None).is_empty());
    }

    #[test]
    fn audio_mime_resolves_from_extension_when_missing() {
        let mut part = FilePart {
            filename: "a.mp3".into(),
            content_type: String::new(),
            bytes: vec![],
        };
        assert_eq!(resolve_audio_content_type(&part), "audio/mpeg");
        part.content_type = "audio/wav".into();
        assert_eq!(resolve_audio_content_type(&part), "audio/wav");
        part.filename = "noext".into();
        part.content_type = String::new();
        assert_eq!(
            resolve_audio_content_type(&part),
            "application/octet-stream"
        );
    }

    #[test]
    fn upstream_error_prefers_the_vendor_envelope() {
        let bytes = br#"{"error":{"message":"bad audio"}}"#;
        assert_eq!(upstream_error(400, bytes), (400, "bad audio".to_string()));
        let bytes = b"plain text upstream";
        assert_eq!(
            upstream_error(500, bytes),
            (500, "plain text upstream".to_string())
        );
        let bytes = b"";
        assert_eq!(
            upstream_error(502, bytes),
            (502, "Upstream error (502)".to_string())
        );
    }
}
