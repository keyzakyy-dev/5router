//! TTS synthesis adapters — the port of `open-sse/handlers/ttsProviders/*`
//! (ADR-133). Each adapter turns text into `{ base64, format }`; the route in
//! [`crate::routes::media_v1`] owns auth, credential selection and the fallback
//! loop, exactly as `src/sse/handlers/tts.js` splits it from
//! `open-sse/handlers/ttsCore.js`.
//!
//! Dispatch mirrors the source: the ten providers in `SPECIAL_ADAPTERS` have
//! bespoke `synthesize()` logic and win first; everything else is dispatched on
//! `ttsConfig.format` through [`generic::HANDLERS`].
//!
//! # Security notes
//!
//! * The two hosts a connection can redirect are `selfhosted-tts` and
//!   `ollama-local` — the source lets those carry their own base URL, and the
//!   value comes from the connection's `providerSpecificData`, never the request.
//! * The HuggingFace handler rejects a model id containing `..` before it
//!   appends it to the registry base URL (`genericFormats.js:44`).
//! * API keys are read from the selected credential and sent only to the
//!   provider's own endpoint; none is echoed in an error message.

pub mod generic;

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use futures_util::StreamExt;
use serde_json::{json, Value};

/// `_base.js:4` — every scraper sends this browser UA.
pub const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36";

/// One adapter's output: base64 audio plus its codec name.
pub type Audio = (String, String);

/// An adapter failure: the status the route answers and its message.
#[derive(Debug)]
pub struct TtsError {
    pub status: u16,
    pub message: String,
}

impl TtsError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        TtsError {
            status,
            message: message.into(),
        }
    }

    /// `throw new Error(msg)` inside an adapter — the route substitutes 502.
    pub fn plain(message: impl Into<String>) -> Self {
        TtsError::new(502, message)
    }
}

pub type Result<T> = std::result::Result<T, TtsError>;

pub const BAD_GATEWAY: u16 = 502;

/// Which `SPECIAL_ADAPTERS` entry a provider id maps to.
pub fn special_adapter(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "google-tts" => "google-tts",
        "edge-tts" => "edge-tts",
        "local-device" => "local-device",
        "elevenlabs" => "elevenlabs",
        "openai" => "openai",
        "openrouter" => "openrouter",
        "gemini" => "gemini",
        "xiaomi-mimo" => "xiaomi-mimo",
        "selfhosted-tts" => "selfhosted-tts",
        "ollama-local" => "ollama-local",
        _ => return None,
    })
}

/// Everything one synthesis call needs besides the text and model.
#[derive(Clone, Default)]
pub struct Params {
    pub response_format: String,
    pub language: String,
    pub style: String,
    /// The whole request body — the source's `options` (ElevenLabs passthrough).
    pub options: Value,
}

/// `getTtsAdapter(provider).synthesize(...)` else `synthesizeViaConfig(...)`
/// (`ttsCore.js:56-68`). `None` means no adapter and no config handler — the
/// route answers the source's 400.
pub async fn synthesize(
    client: &reqwest::Client,
    provider: &str,
    model: &str,
    credentials: Option<&Value>,
    text: &str,
    params: &Params,
) -> Option<Result<Audio>> {
    match special_adapter(provider) {
        Some("google-tts") => Some(google_tts::synthesize(client, model, text).await),
        Some("edge-tts") => Some(edge_tts::synthesize(client, model, text).await),
        Some("local-device") => Some(local_device::synthesize(text, model).await),
        Some("elevenlabs") => {
            Some(elevenlabs::synthesize(client, model, credentials, text, params).await)
        }
        Some("openai") => Some(openai_tts::synthesize(client, model, credentials, text).await),
        Some("openrouter") => Some(openrouter::synthesize(client, model, credentials, text).await),
        Some("gemini") => Some(gemini::synthesize(client, model, credentials, text, params).await),
        Some("xiaomi-mimo") => {
            Some(xiaomi_mimo::synthesize(client, model, credentials, text, params).await)
        }
        Some("selfhosted-tts") => {
            Some(selfhosted_tts::synthesize(client, model, credentials, text, params).await)
        }
        Some("ollama-local") => {
            Some(ollama_local::synthesize(client, model, credentials, text, params).await)
        }
        _ => synthesize_via_config(client, provider, model, credentials, text).await,
    }
}

/// `synthesizeViaConfig` (`index.js:34`) — dispatch on `ttsConfig.format`.
async fn synthesize_via_config(
    client: &reqwest::Client,
    provider: &str,
    model: &str,
    credentials: Option<&Value>,
    text: &str,
) -> Option<Result<Audio>> {
    let cfg = provider_registry::media_config(provider)
        .and_then(|m| m.get("ttsConfig").cloned())
        .filter(|cfg| !cfg.is_null())?;
    let format = cfg.get("format").and_then(Value::as_str)?;
    let base_url = cfg.get("baseUrl").and_then(Value::as_str)?;
    let auth_type = cfg.get("authType").and_then(Value::as_str).unwrap_or("");
    let api_key = credentials
        .and_then(|c| c.get("apiKey"))
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty());

    let known: Vec<String> = provider_registry::models_for(provider)
        .and_then(|v| v.as_array().cloned())
        .map(|models| {
            models
                .iter()
                .filter(|m| {
                    m.get("kind")
                        .or_else(|| m.get("type"))
                        .and_then(Value::as_str)
                        == Some("tts")
                })
                .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let default_model = known.first().cloned().unwrap_or_default();
    let (model_id, voice_id) = parse_model_voice(model, &default_model, "", &known);

    if !generic::handler(format) {
        return None;
    }
    if auth_type != "none" && api_key.is_none() {
        return Some(Err(TtsError::plain(format!("{provider} API key required"))));
    }
    let input = generic::HandlerInput {
        base_url,
        api_key,
        text,
        model_id: &model_id,
        voice_id: &voice_id,
    };
    Some(
        generic::run(client, format, &input)
            .await
            .unwrap_or_else(|| {
                Err(TtsError::plain(format!(
                    "Provider '{provider}' does not support TTS via this route."
                )))
            }),
    )
}

// ------------------------------------------------------------------ helpers

/// `responseToBase64` (`_base.js:7`) — a sub-100-byte body is an empty answer.
pub async fn response_to_base64(res: reqwest::Response, default_format: &str) -> Result<Audio> {
    let ctype = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    let status = res.status().as_u16();
    let bytes = res
        .bytes()
        .await
        .map_err(|e| TtsError::plain(e.to_string()))?;
    if bytes.len() < 100 {
        return Err(TtsError::plain("Upstream returned empty audio"));
    }
    let format = if ctype.contains("wav") {
        "wav"
    } else if ctype.contains("mpeg") || ctype.contains("mp3") {
        "mp3"
    } else if ctype.contains("ogg") {
        "ogg"
    } else if ctype.contains("pcm") {
        "pcm"
    } else {
        let _ = status;
        default_format
    };
    Ok((b64(&bytes), format.to_string()))
}

pub fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// `throwUpstreamError` (`_base.js:19`).
pub async fn throw_upstream_error(res: reqwest::Response) -> TtsError {
    let status = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    let parsed: Option<Value> = serde_json::from_str(&text).ok();
    let message = parsed
        .as_ref()
        .and_then(|p| {
            p.pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| p.get("message").and_then(Value::as_str))
                .or_else(|| p.pointer("/detail/message").and_then(Value::as_str))
                .or_else(|| p.get("detail").and_then(Value::as_str))
                .map(str::to_string)
        })
        .filter(|m| !m.is_empty())
        .or_else(|| Some(text.clone()).filter(|t| !t.is_empty()))
        .unwrap_or_else(|| format!("Upstream error ({status})"));
    TtsError::plain(message)
}

/// `parseModelVoice` (`_base.js:30`) — known ids win (longest first), then the
/// last `/`, then every value is a voice.
pub fn parse_model_voice(
    model: &str,
    default_model: &str,
    default_voice: &str,
    known: &[String],
) -> (String, String) {
    if model.is_empty() {
        return (default_model.to_string(), default_voice.to_string());
    }
    let mut ids: Vec<&String> = known.iter().filter(|id| !id.is_empty()).collect();
    ids.sort_by_key(|id| std::cmp::Reverse(id.len()));
    for id in ids {
        if model == id {
            return (id.clone(), default_voice.to_string());
        }
        if let Some(rest) = model.strip_prefix(&format!("{id}/")) {
            return (id.clone(), rest.to_string());
        }
    }
    if let Some(idx) = model.rfind('/') {
        if idx > 0 {
            return (model[..idx].to_string(), model[idx + 1..].to_string());
        }
    }
    let model_id = if default_model.is_empty() {
        model
    } else {
        default_model
    };
    let voice = if default_voice.is_empty() {
        model
    } else {
        default_voice
    };
    (model_id.to_string(), voice.to_string())
}

/// `pcmToWav` (`gemini.js:34`) — 44-byte RIFF header over 24 kHz mono 16-bit.
pub fn pcm_to_wav(pcm: &[u8]) -> Vec<u8> {
    const SAMPLE_RATE: u32 = 24000;
    const CHANNELS: u16 = 1;
    const BITS: u16 = 16;
    let data_size = pcm.len() as u32;
    let byte_rate = SAMPLE_RATE * CHANNELS as u32 * BITS as u32 / 8;
    let block_align = CHANNELS * BITS / 8;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_size).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&BITS.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// One cached token with a TTL, shared across requests.
pub struct TtlCache<T> {
    slot: Mutex<Option<(T, Instant)>>,
    ttl: Duration,
}

impl<T: Clone> TtlCache<T> {
    pub const fn new(ttl: Duration) -> Self {
        TtlCache {
            slot: Mutex::new(None),
            ttl,
        }
    }

    pub fn get(&self) -> Option<T> {
        let guard = self.slot.lock().ok()?;
        guard
            .as_ref()
            .filter(|(_, at)| at.elapsed() < self.ttl)
            .map(|(v, _)| v.clone())
    }

    pub fn set(&self, value: T) {
        if let Ok(mut guard) = self.slot.lock() {
            *guard = Some((value, Instant::now()));
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.slot.lock() {
            *guard = None;
        }
    }
}

// ------------------------------------------------------------------ google-tts

pub mod google_tts {
    //! `ttsProviders/googleTts.js` — scrape `f.sid`/`bl` from translate.google.com,
    //! then POST the `jQ1olc` batchexecute RPC.

    use super::*;

    const REFRESH: Duration = Duration::from_secs(11 * 60);

    #[derive(Clone)]
    struct Token {
        f_sid: String,
        bl: String,
    }

    static TOKEN: OnceLock<TtlCache<Token>> = OnceLock::new();
    fn token_cache() -> &'static TtlCache<Token> {
        TOKEN.get_or_init(|| TtlCache::new(REFRESH))
    }

    static IDX: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    async fn get_token(client: &reqwest::Client) -> Result<Token> {
        if let Some(token) = token_cache().get() {
            return Ok(token);
        }
        let res = client
            .get("https://translate.google.com/")
            .header(reqwest::header::USER_AGENT, UA)
            .send()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if !res.status().is_success() {
            return Err(TtsError::plain(format!(
                "Google translate fetch failed: {}",
                res.status().as_u16()
            )));
        }
        let html = res.text().await.unwrap_or_default();
        let grab = |key: &str| -> Option<String> {
            let needle = format!("\"{key}\":\"");
            let start = html.find(&needle)? + needle.len();
            let end = html[start..].find('"')? + start;
            Some(html[start..end].to_string())
        };
        let (Some(f_sid), Some(bl)) = (grab("FdrFJe"), grab("cfb2h")) else {
            return Err(TtsError::plain("Failed to parse Google token"));
        };
        let token = Token { f_sid, bl };
        token_cache().set(token.clone());
        Ok(token)
    }

    /// Strip characters Google's RPC rejects, then spell sentence breaks as
    /// periods (`googleTts.js:27`).
    pub fn clean_text(text: &str) -> String {
        let stripped: String = text
            .chars()
            .map(|c| match c {
                '@' | '^' | '*' | '(' | ')' | '\\' | '/' | '-' | '_' | '+' | '=' | '>' | '<'
                | '"' | '\'' | '\u{201c}' | '\u{201d}' | '\u{3010}' | '\u{3011}' => ' ',
                other => other,
            })
            .collect();
        stripped.replace(", ", ". ")
    }

    pub async fn synthesize(client: &reqwest::Client, model: &str, text: &str) -> Result<Audio> {
        let lang = if model.is_empty() { "en" } else { model };
        let token = get_token(client).await?;
        let clean = clean_text(text);
        let idx = IDX.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let req_id = idx * 100_000 + 1000 + fastrand() % 9000u64;

        // `new URLSearchParams({...})`: separators stay literal, only values are
        // escaped (`googleTts.js:33-42`). Encoding the whole string sends one
        // key and the RPC answers empty.
        let query = format!(
            "rpcids=jQ1olc&f.sid={}&bl={}&hl={}&soc-app=1&soc-platform=1&soc-device=1&_reqid={req_id}&rt=c",
            enc(&token.f_sid),
            enc(&token.bl),
            enc(lang)
        );
        let payload = json!([clean, lang, null, "undefined", [0]]);
        let freq = json!([[["jQ1olc", payload.to_string(), null, "generic"]]]).to_string();
        let body = format!("f.req={}", enc(&freq));

        let res = client
            .post(format!(
                "https://translate.google.com/_/TranslateWebserverUi/data/batchexecute?{query}"
            ))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(reqwest::header::REFERER, "https://translate.google.com/")
            .body(body)
            .send()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if !res.status().is_success() {
            return Err(TtsError::plain(format!(
                "Google TTS failed: {}",
                res.status().as_u16()
            )));
        }
        let data = res.text().await.unwrap_or_default();
        let Some(line) = data.split('\n').nth(3) else {
            return Err(TtsError::plain("Google TTS returned empty audio"));
        };
        let Ok(split) = serde_json::from_str::<Value>(line) else {
            return Err(TtsError::plain("Google TTS returned empty audio"));
        };
        let audio = split
            .get(0)
            .and_then(|s| s.get(2))
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.get(0).and_then(Value::as_str).map(str::to_string));
        let Some(audio) = audio.filter(|a| a.len() >= 100) else {
            return Err(TtsError::plain("Google TTS returned empty audio"));
        };
        Ok((audio, "mp3".to_string()))
    }

    fn enc(s: &str) -> String {
        percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
    }

    /// `Math.floor(1000 + Math.random() * 9000)` — collisions are harmless.
    fn fastrand() -> u64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(1);
        nanos % 9000
    }
}

// ------------------------------------------------------------------ edge-tts

pub mod edge_tts {
    //! `ttsProviders/edgeTts.js` — Bing translator token + `tfettts`.

    use super::*;

    const REFRESH: Duration = Duration::from_secs(5 * 60);

    #[derive(Clone)]
    struct Token {
        key: String,
        token: String,
        cookie: String,
    }

    static TOKEN: OnceLock<TtlCache<Token>> = OnceLock::new();
    fn token_cache() -> &'static TtlCache<Token> {
        TOKEN.get_or_init(|| TtlCache::new(REFRESH))
    }

    async fn get_token(client: &reqwest::Client) -> Result<Token> {
        if let Some(token) = token_cache().get() {
            return Ok(token);
        }
        let res = client
            .get("https://www.bing.com/translator")
            .header(reqwest::header::USER_AGENT, UA)
            .header(reqwest::header::ACCEPT_LANGUAGE, "vi,en-US;q=0.9,en;q=0.8")
            .send()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if !res.status().is_success() {
            return Err(TtsError::plain(format!(
                "Bing translator fetch failed: {}",
                res.status().as_u16()
            )));
        }
        let cookie = res
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .map(|c| c.split(';').next().unwrap_or("").to_string())
            .collect::<Vec<_>>()
            .join("; ");
        let html = res.text().await.unwrap_or_default();
        let Some(token) = parse_bing_token(&html) else {
            return Err(TtsError::plain("Failed to parse Bing token"));
        };
        let token = Token {
            key: token.0,
            token: token.1,
            cookie,
        };
        token_cache().set(token.clone());
        Ok(token)
    }

    /// `params_AbusePreventionHelper = [key,"token",...]`.
    fn parse_bing_token(html: &str) -> Option<(String, String)> {
        let needle = "params_AbusePreventionHelper";
        let start = html.find(needle)? + needle.len();
        let rest = &html[start..];
        let open = rest.find('[')?;
        let inner = &rest[open + 1..];
        let comma = inner.find(',')?;
        let key = inner[..comma].trim().trim_matches('"').to_string();
        let after = &inner[comma + 1..];
        let end = after.find(',')?;
        let token = after[..end].trim().trim_matches('"').to_string();
        Some((key, token))
    }

    /// The SSML body Bing expects; gender follows the voice id's `male` substring.
    fn ssml(text: &str, voice_id: &str) -> String {
        let parts: Vec<&str> = voice_id.split('-').collect();
        let xml_lang = parts.iter().take(2).cloned().collect::<Vec<_>>().join("-");
        let gender = if voice_id.to_lowercase().contains("male") {
            "Male"
        } else {
            "Female"
        };
        format!(
            "<speak version='1.0' xml:lang='{xml_lang}'><voice xml:lang='{xml_lang}' xml:gender='{gender}' name='{voice_id}'><prosody rate='0.00%'>{text}</prosody></voice></speak>"
        )
    }

    async fn tts_request(
        client: &reqwest::Client,
        text: &str,
        voice_id: &str,
        token: &Token,
    ) -> Result<reqwest::Response> {
        let body = format!(
            "ssml={}&token={}&key={}",
            enc(&ssml(text, voice_id)),
            enc(&token.token),
            enc(&token.key)
        );
        let mut req = client
            .post("https://www.bing.com/tfettts?isVertical=1&&IG=1&IID=translator.5023&SFX=1")
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(reqwest::header::ACCEPT, "*/*")
            .header(reqwest::header::ORIGIN, "https://www.bing.com")
            .header(reqwest::header::REFERER, "https://www.bing.com/translator")
            .header(reqwest::header::USER_AGENT, UA)
            .body(body);
        if !token.cookie.is_empty() {
            req = req.header(reqwest::header::COOKIE, &token.cookie);
        }
        req.send().await.map_err(|e| TtsError::plain(e.to_string()))
    }

    fn enc(s: &str) -> String {
        percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
    }

    pub async fn synthesize(client: &reqwest::Client, model: &str, text: &str) -> Result<Audio> {
        let voice_id = if model.is_empty() {
            "vi-VN-HoaiMyNeural"
        } else {
            model
        };
        let mut token = get_token(client).await?;
        let mut res = tts_request(client, text, voice_id, &token).await?;
        if matches!(res.status().as_u16(), 429 | 403) {
            token_cache().clear();
            token = get_token(client).await?;
            res = tts_request(client, text, voice_id, &token).await?;
        }
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let body = res.text().await.unwrap_or_default();
            let suffix = if body.is_empty() {
                String::new()
            } else {
                format!(" - {body}")
            };
            return Err(TtsError::plain(format!(
                "Bing TTS failed: {status}{suffix}"
            )));
        }
        let bytes = res
            .bytes()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if bytes.len() < 1024 {
            return Err(TtsError::plain("Bing TTS returned empty audio"));
        }
        Ok((b64(&bytes), "mp3".to_string()))
    }
}

// -------------------------------------------------------------- local-device

pub mod local_device {
    //! `ttsProviders/localDevice.js` — macOS `say`/Windows SAPI, then ffmpeg.

    use super::*;

    pub async fn synthesize(text: &str, model: &str) -> Result<Audio> {
        let dir = temp_dir()?;
        let aiff = dir.join("out.aiff");
        let mp3 = dir.join("out.mp3");
        let result = run(text, model, &aiff, &mp3).await;
        let _ = std::fs::remove_dir_all(&dir);
        let bytes = result?;
        Ok((b64(&bytes), "mp3".to_string()))
    }

    fn temp_dir() -> Result<std::path::PathBuf> {
        let base = std::env::temp_dir();
        let dir = base.join(format!(
            "tts-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).map_err(|e| TtsError::plain(e.to_string()))?;
        Ok(dir)
    }

    async fn run(
        text: &str,
        model: &str,
        aiff: &std::path::Path,
        mp3: &std::path::Path,
    ) -> Result<Vec<u8>> {
        let mut say = tokio::process::Command::new("say");
        if !model.is_empty() {
            say.arg("-v").arg(model);
        }
        let out = say
            .arg("-o")
            .arg(aiff)
            .arg(text)
            .output()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if !out.status.success() {
            return Err(TtsError::plain(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        let out = tokio::process::Command::new("ffmpeg")
            .arg("-y")
            .arg("-i")
            .arg(aiff)
            .args(["-codec:a", "libmp3lame", "-qscale:a", "4"])
            .arg(mp3)
            .output()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if !out.status.success() {
            return Err(TtsError::plain(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        std::fs::read(mp3).map_err(|e| TtsError::plain(e.to_string()))
    }
}

// ------------------------------------------------------------------ elevenlabs

pub mod elevenlabs {
    //! `ttsProviders/elevenlabs.js`.

    use super::*;

    /// `OUTPUT_FORMATS` (`elevenlabs.js:46`) — `json` is the router's envelope,
    /// not a codec, so it falls back to mp3.
    fn output_format(response_format: &str) -> (&'static str, &'static str) {
        match response_format {
            "opus" => ("opus_48000_128", "opus"),
            "wav" => ("wav_24000", "wav"),
            "pcm" => ("pcm_24000", "pcm"),
            _ => ("mp3_44100_128", "mp3"),
        }
    }

    const PASSTHROUGH: [&str; 6] = [
        "voice_settings",
        "seed",
        "apply_text_normalization",
        "previous_text",
        "next_text",
        "pronunciation_dictionary_locators",
    ];

    pub async fn synthesize(
        client: &reqwest::Client,
        model: &str,
        credentials: Option<&Value>,
        raw_text: &str,
        params: &Params,
    ) -> Result<Audio> {
        let text = raw_text.trim();
        let Some(api_key) = credentials
            .and_then(|c| c.get("apiKey"))
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
        else {
            return Err(TtsError::plain("ElevenLabs API key required"));
        };
        let mut model_id = "eleven_flash_v2_5".to_string();
        let mut voice_id = model.to_string();
        if model.contains('/') {
            let mut parts = model.split('/');
            model_id = parts.next().unwrap_or("").to_string();
            voice_id = parts.next().unwrap_or("").to_string();
        } else if model.starts_with("eleven_") {
            if let Some(voice) = params.options.get("voice").and_then(Value::as_str) {
                if !voice.is_empty() {
                    voice_id = voice.to_string();
                }
            }
        }

        let (param, format) = output_format(&params.response_format);
        let mut body = json!({"text": text, "model_id": model_id});
        if !params.language.is_empty() {
            body["language_code"] = json!(params.language);
        }
        for key in PASSTHROUGH {
            if let Some(value) = params.options.get(key) {
                if !value.is_null() {
                    body[key] = value.clone();
                }
            }
        }

        let url = format!(
            "https://api.elevenlabs.io/v1/text-to-speech/{}?output_format={param}",
            percent_encoding::utf8_percent_encode(&voice_id, percent_encoding::NON_ALPHANUMERIC)
        );
        let res = client
            .post(url)
            .header("xi-api-key", api_key)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if !res.status().is_success() {
            let upstream = res.status().as_u16();
            let status = if [400, 404, 422].contains(&upstream) {
                400
            } else {
                upstream
            };
            let err: Value = res.json().await.unwrap_or(json!({}));
            let message = err
                .pointer("/detail/message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("ElevenLabs TTS failed: {upstream}"));
            return Err(TtsError::new(status, message));
        }
        let bytes = res
            .bytes()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if bytes.len() < 1024 {
            return Err(TtsError::plain("ElevenLabs TTS returned empty audio"));
        }
        Ok((b64(&bytes), format.to_string()))
    }
}

// ---------------------------------------------------------------------- openai

pub mod openai_tts {
    //! `ttsProviders/openai.js` — model is `tts-model/voice`, or a bare voice.

    use super::*;

    pub async fn synthesize(
        client: &reqwest::Client,
        model: &str,
        credentials: Option<&Value>,
        text: &str,
    ) -> Result<Audio> {
        let Some(creds) = credentials else {
            return Err(TtsError::plain("No OpenAI API key configured"));
        };
        let Some(api_key) = creds
            .get("apiKey")
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
        else {
            return Err(TtsError::plain("No OpenAI API key configured"));
        };
        let default_model = provider_registry::media_config("openai")
            .and_then(|m| m.pointer("/ttsConfig/defaultModel").cloned())
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();

        let mut tts_model = default_model;
        let mut voice = "alloy".to_string();
        if model.contains('/') {
            let parts: Vec<&str> = model.split('/').collect();
            if parts.len() == 2 {
                tts_model = parts[0].to_string();
                voice = parts[1].to_string();
            }
        } else if !model.is_empty() {
            voice = model.to_string();
        }

        let base_url = creds
            .get("baseUrl")
            .and_then(Value::as_str)
            .filter(|b| !b.is_empty())
            .unwrap_or("https://api.openai.com")
            .trim_end_matches('/')
            .to_string();
        let res = client
            .post(format!("{base_url}/v1/audio/speech"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .bearer_auth(api_key)
            .json(&json!({"model": tts_model, "voice": voice, "input": text}))
            .send()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let err: Value = res.json().await.unwrap_or(json!({}));
            let message = err
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("OpenAI TTS failed: {status}"));
            return Err(TtsError::plain(message));
        }
        let bytes = res
            .bytes()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        Ok((b64(&bytes), "mp3".to_string()))
    }
}

// ------------------------------------------------------------------ openrouter

pub mod openrouter {
    //! `ttsProviders/openrouter.js` — chat completions with the audio modality,
    //! read back from the SSE stream.

    use super::*;

    pub async fn synthesize(
        client: &reqwest::Client,
        model: &str,
        credentials: Option<&Value>,
        text: &str,
    ) -> Result<Audio> {
        let Some(api_key) = credentials
            .and_then(|c| c.get("apiKey"))
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
        else {
            return Err(TtsError::plain("No OpenRouter API key configured"));
        };
        let cfg = provider_registry::media_config("openrouter")
            .and_then(|m| m.get("ttsConfig").cloned())
            .unwrap_or(Value::Null);
        let default_model = cfg
            .get("defaultModel")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let base_url = cfg.get("baseUrl").and_then(Value::as_str).unwrap_or("");

        let mut tts_model = default_model;
        let mut voice = "alloy".to_string();
        if let Some(idx) = model.rfind('/') {
            let maybe_voice = &model[idx + 1..];
            let maybe_model = &model[..idx];
            if maybe_model.contains('/') {
                tts_model = maybe_model.to_string();
                voice = maybe_voice.to_string();
            } else {
                voice = model.to_string();
            }
        } else if !model.is_empty() {
            voice = model.to_string();
        }

        let mut req = client
            .post(base_url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .bearer_auth(api_key);
        if let Some(headers) = cfg.get("headers").and_then(Value::as_object) {
            for (name, value) in headers {
                if let Ok(name) = reqwest::header::HeaderName::from_bytes(name.as_bytes()) {
                    if let Some(value) = value.as_str() {
                        req = req.header(name, value);
                    }
                }
            }
        }
        let res = req
            .json(&json!({
                "model": tts_model,
                "modalities": ["text", "audio"],
                "audio": {"voice": voice, "format": "wav"},
                "stream": true,
                "messages": [{"role": "user", "content": text}],
            }))
            .send()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let err: Value = res.json().await.unwrap_or(json!({}));
            let message = err
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("OpenRouter TTS failed: {status}"));
            return Err(TtsError::plain(message));
        }

        let mut chunks = String::new();
        let mut stream = res.bytes_stream();
        let mut buffer = String::new();
        while let Some(chunk) = stream.next().await {
            let Ok(chunk) = chunk else { continue };
            buffer.push_str(&String::from_utf8_lossy(&chunk));
            let mut lines: Vec<String> = buffer.split('\n').map(str::to_string).collect();
            buffer = lines.pop().unwrap_or_default();
            for line in lines {
                let Some(payload) = line.strip_prefix("data: ") else {
                    continue;
                };
                if payload.trim() == "[DONE]" {
                    continue;
                }
                if let Ok(json) = serde_json::from_str::<Value>(payload) {
                    if let Some(data) = json
                        .pointer("/choices/0/delta/audio/data")
                        .and_then(Value::as_str)
                    {
                        chunks.push_str(data);
                    }
                }
            }
        }
        if chunks.is_empty() {
            return Err(TtsError::plain("OpenRouter TTS returned no audio data"));
        }
        Ok((chunks, "wav".to_string()))
    }
}

// ---------------------------------------------------------------------- gemini

pub mod gemini {
    //! `ttsProviders/gemini.js` — generateContent with the AUDIO modality, then
    //! wrap the raw PCM in a WAV header.

    use super::*;

    pub const FALLBACK_MODEL: &str = "gemini-3.1-flash-tts-preview";
    pub const DEFAULT_VOICE: &str = "Kore";

    /// `KNOWN_MODELS` — the registry's own list, `gemini-tts-models`, and every
    /// `tts`-kind Gemini model, deduplicated in that order (`gemini.js:8`).
    pub fn known_models() -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut push = |id: Option<&str>| {
            if let Some(id) = id.filter(|id| !id.is_empty()) {
                if !out.iter().any(|existing| existing == id) {
                    out.push(id.to_string());
                }
            }
        };
        if let Some(models) = provider_registry::media_config("gemini")
            .and_then(|m| m.pointer("/ttsConfig/models").cloned())
            .and_then(|v| v.as_array().cloned())
        {
            for model in &models {
                push(model.get("id").and_then(Value::as_str));
            }
        }
        if let Some(models) =
            provider_registry::models_for("gemini-tts-models").and_then(|v| v.as_array().cloned())
        {
            for model in &models {
                push(model.get("id").and_then(Value::as_str));
            }
        }
        if let Some(models) =
            provider_registry::models_for("gemini").and_then(|v| v.as_array().cloned())
        {
            for model in models {
                if model
                    .get("kind")
                    .or_else(|| model.get("type"))
                    .and_then(Value::as_str)
                    == Some("tts")
                {
                    push(model.get("id").and_then(Value::as_str));
                }
            }
        }
        out
    }

    pub fn default_model() -> String {
        known_models()
            .first()
            .cloned()
            .unwrap_or_else(|| FALLBACK_MODEL.to_string())
    }

    fn parse_input(input: &str, known: &[String], default_model: &str) -> (String, String) {
        if input.is_empty() {
            return (default_model.to_string(), DEFAULT_VOICE.to_string());
        }
        for id in known {
            if input == id {
                return (id.clone(), DEFAULT_VOICE.to_string());
            }
            if let Some(rest) = input.strip_prefix(&format!("{id}/")) {
                return (id.clone(), rest.to_string());
            }
        }
        (default_model.to_string(), input.to_string())
    }

    /// `buildPrompt` — a text that already carries a style instruction is sent
    /// verbatim; otherwise the "Say:" prefix forces TTS mode.
    pub fn build_prompt(text: &str, language: &str) -> String {
        if text.rfind(": ").is_some() {
            return text.to_string();
        }
        if language.is_empty() {
            format!("Say: {text}")
        } else {
            format!("Say in {language}: {text}")
        }
    }

    pub async fn synthesize(
        client: &reqwest::Client,
        model: &str,
        credentials: Option<&Value>,
        text: &str,
        params: &Params,
    ) -> Result<Audio> {
        let Some(api_key) = credentials
            .and_then(|c| c.get("apiKey"))
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
        else {
            return Err(TtsError::plain("No Gemini API key configured"));
        };
        let known = known_models();
        let default = default_model();
        let (model_id, voice_id) = parse_input(model, &known, &default);
        let base = provider_registry::media_config("gemini")
            .and_then(|m| m.pointer("/ttsConfig/baseUrl").cloned())
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "https://generativelanguage.googleapis.com/v1beta/models".into());

        let res = client
            .post(format!(
                "{base}/{model_id}:generateContent?key={}",
                percent_encoding::utf8_percent_encode(api_key, percent_encoding::NON_ALPHANUMERIC)
            ))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&json!({
                "contents": [{"parts": [{"text": build_prompt(text, &params.language)}]}],
                "generationConfig": {
                    "responseModalities": ["AUDIO"],
                    "speechConfig": {"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": voice_id}}},
                },
            }))
            .send()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let err: Value = res.json().await.unwrap_or(json!({}));
            let message = err
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("Gemini TTS failed: {status}"));
            return Err(TtsError::plain(message));
        }
        let data: Value = res.json().await.unwrap_or(json!({}));
        let audio = data
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
            .and_then(|parts| {
                parts.iter().find_map(|p| {
                    p.pointer("/inlineData/data")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
            });
        let Some(audio) = audio else {
            let reason = data
                .pointer("/candidates/0/finishReason")
                .and_then(Value::as_str)
                .or_else(|| {
                    data.pointer("/promptFeedback/blockReason")
                        .and_then(Value::as_str)
                })
                .unwrap_or("unknown");
            return Err(TtsError::plain(format!(
                "Gemini TTS returned no audio (finishReason: {reason}, voice: {voice_id}, model: {model_id})"
            )));
        };
        let pcm = base64::engine::general_purpose::STANDARD
            .decode(audio)
            .unwrap_or_default();
        Ok((b64(&pcm_to_wav(&pcm)), "wav".to_string()))
    }
}

// ------------------------------------------------------------------ xiaomi-mimo

pub mod xiaomi_mimo {
    //! `ttsProviders/xiaomi-mimo.js` — chat completions, text in the assistant
    //! turn, style/language in the user turn, voice in `audio.voice`.

    use super::*;

    pub const DEFAULT_MODEL: &str = "mimo-v2.5-tts";
    pub const DEFAULT_VOICE: &str = "mimo_default";

    pub async fn synthesize(
        client: &reqwest::Client,
        model: &str,
        credentials: Option<&Value>,
        text: &str,
        params: &Params,
    ) -> Result<Audio> {
        let Some(api_key) = credentials
            .and_then(|c| c.get("apiKey"))
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
        else {
            return Err(TtsError::plain("xiaomi-mimo API key required"));
        };
        let (model_id, voice_id) = parse_model_voice(
            model,
            DEFAULT_MODEL,
            DEFAULT_VOICE,
            &[DEFAULT_MODEL.to_string()],
        );

        let mut instructions: Vec<String> = Vec::new();
        if !params.language.is_empty() {
            instructions.push(format!("Speak in {}.", params.language));
        }
        if !params.style.is_empty() {
            instructions.push(params.style.clone());
        }

        let mut messages = vec![json!({"role": "assistant", "content": text})];
        if !instructions.is_empty() {
            messages.insert(
                0,
                json!({"role": "user", "content": instructions.join(" ")}),
            );
        }
        let voice = if voice_id.is_empty() {
            DEFAULT_VOICE
        } else {
            voice_id.as_str()
        };

        let res = client
            .post("https://api.xiaomimimo.com/v1/chat/completions")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .bearer_auth(api_key)
            .json(&json!({
                "model": model_id,
                "stream": false,
                "messages": messages,
                "audio": {"format": "wav", "voice": voice},
            }))
            .send()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        let status = res.status().as_u16();
        let raw = res.text().await.unwrap_or_default();
        let data: Value = serde_json::from_str(&raw).unwrap_or(json!({}));
        let upstream_message = data
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(str::to_string);
        if !(200..300).contains(&status) {
            return Err(TtsError::plain(upstream_message.unwrap_or_else(|| {
                if raw.is_empty() {
                    format!("MiMo TTS error ({status})")
                } else {
                    raw
                }
            })));
        }
        let Some(audio) = data
            .pointer("/choices/0/message/audio/data")
            .and_then(Value::as_str)
            .filter(|a| !a.is_empty())
        else {
            return Err(TtsError::plain(
                upstream_message.unwrap_or_else(|| "MiMo TTS returned no audio".into()),
            ));
        };
        let format = data
            .pointer("/choices/0/message/audio/format")
            .and_then(Value::as_str)
            .unwrap_or("wav");
        Ok((audio.to_string(), format.to_string()))
    }
}

// -------------------------------------------------------------- selfhosted-tts

pub mod selfhosted_tts {
    //! `ttsProviders/selfhostedTts.js` — the one OpenAI-compatible TTS adapter
    //! that reads its base URL from the connection rather than the registry.

    use super::*;

    const DEFAULT_BASE_URL: &str = "http://localhost:8880";
    const DEFAULT_MODEL: &str = "kokoro";
    const DEFAULT_VOICE: &str = "af_heart";

    pub async fn synthesize(
        client: &reqwest::Client,
        model: &str,
        credentials: Option<&Value>,
        text: &str,
        params: &Params,
    ) -> Result<Audio> {
        let raw = credentials
            .and_then(|c| {
                c.pointer("/providerSpecificData/baseUrl")
                    .and_then(Value::as_str)
                    .or_else(|| c.get("baseUrl").and_then(Value::as_str))
            })
            .unwrap_or(DEFAULT_BASE_URL);
        let base = strip_endpoint(raw);

        let parts: Vec<&str> = model.split('/').filter(|p| !p.is_empty()).collect();
        let (tts_model, voice) = match parts.len() {
            0 => (DEFAULT_MODEL.to_string(), DEFAULT_VOICE.to_string()),
            1 => (parts[0].to_string(), DEFAULT_VOICE.to_string()),
            _ => (parts[0].to_string(), parts[1..].join("/")),
        };

        let mut req = client
            .post(format!("{base}/v1/audio/speech"))
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        if let Some(api_key) = credentials
            .and_then(|c| c.get("apiKey"))
            .and_then(Value::as_str)
        {
            if !api_key.is_empty() {
                req = req.bearer_auth(api_key);
            }
        }
        let res = req
            .json(&json!({
                "model": tts_model,
                "voice": voice,
                "input": text,
                "response_format": params.response_format,
            }))
            .send()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let err: Value = res.json().await.unwrap_or(json!({}));
            let message = err
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("Self-hosted TTS failed: {status}"));
            return Err(TtsError::plain(message));
        }
        let bytes = res
            .bytes()
            .await
            .map_err(|e| TtsError::plain(e.to_string()))?;
        Ok((b64(&bytes), params.response_format.clone()))
    }

    /// Tolerate a base URL pasted with a trailing slash or the endpoint itself.
    fn strip_endpoint(raw: &str) -> String {
        let trimmed = raw.trim_end_matches('/');
        let trimmed = trimmed.strip_suffix("/v1/audio/speech").unwrap_or(trimmed);
        let trimmed = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
        trimmed.to_string()
    }
}

// ------------------------------------------------------------------ ollama-local

pub mod ollama_local {
    //! `ttsProviders/ollamaLocal.js` — phonon model + voice selection, with the
    //! 404 model-discovery and 400 voice retries.

    use super::*;

    const DEFAULT_MODEL: &str = "phonon:multilingual";
    const DEFAULT_VOICE: &str = "default";

    pub async fn synthesize(
        client: &reqwest::Client,
        model: &str,
        credentials: Option<&Value>,
        text: &str,
        params: &Params,
    ) -> Result<Audio> {
        let raw_host = credentials
            .and_then(|c| {
                c.pointer("/providerSpecificData/baseUrl")
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or("http://localhost:11434");
        let host = strip_host(raw_host);

        let parts: Vec<&str> = model.split('/').filter(|p| !p.is_empty()).collect();
        let (mut tts_model, voice) = match parts.len() {
            0 => (DEFAULT_MODEL.to_string(), DEFAULT_VOICE.to_string()),
            1 if parts[0].starts_with("phonon") => {
                (parts[0].to_string(), DEFAULT_VOICE.to_string())
            }
            1 => (DEFAULT_MODEL.to_string(), parts[0].to_string()),
            _ => (parts[0].to_string(), parts[1..].join("/")),
        };

        let upstream_format = if params.response_format == "pcm" {
            "pcm"
        } else {
            "wav"
        };
        let payload = json!({
            "model": tts_model,
            "input": text,
            "voice": voice,
            "response_format": upstream_format,
        });
        let api_key = credentials
            .and_then(|c| c.get("apiKey"))
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty());

        let post = |body: Value| {
            let url = format!("{host}/v1/audio/speech");
            let mut req = client
                .post(url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .json(&body);
            if let Some(api_key) = api_key {
                req = req.bearer_auth(api_key);
            }
            async move { req.send().await }
        };

        let mut res = match post(payload.clone()).await {
            Ok(res) => res,
            Err(e) => return Err(connect_error(e, &host)),
        };

        if res.status().as_u16() == 404 && tts_model.starts_with("phonon") {
            let mut alt: Option<String> = None;
            if let Ok(tags) = client.get(format!("{host}/api/tags")).send().await {
                if tags.status().is_success() {
                    let data: Value = tags.json().await.unwrap_or(json!({}));
                    alt = data
                        .get("models")
                        .and_then(Value::as_array)
                        .and_then(|models| {
                            models.iter().find_map(|m| {
                                m.get("name")
                                    .or_else(|| m.get("model"))
                                    .and_then(Value::as_str)
                                    .filter(|name| name.starts_with("phonon") && *name != tts_model)
                                    .map(str::to_string)
                            })
                        });
                }
            }
            if alt.is_none() {
                alt = match tts_model.as_str() {
                    "phonon" => Some("phonon:multilingual".to_string()),
                    "phonon:multilingual" => Some("phonon:latest".to_string()),
                    _ => None,
                };
            }
            if let Some(alt_model) = alt {
                let mut retry = payload.clone();
                retry["model"] = json!(alt_model);
                match post(retry).await {
                    Ok(retry_res) => {
                        if retry_res.status().is_success() {
                            return response_to_base64(retry_res, &fallback_format(params)).await;
                        }
                        res = retry_res;
                        tts_model = alt_model;
                    }
                    Err(e) => return Err(connect_error(e, &host)),
                }
            }
        }

        if res.status().as_u16() == 400 && voice != DEFAULT_VOICE {
            let err_text = res.text().await.unwrap_or_default();
            if err_text.contains("voice") && err_text.contains("not found") {
                let mut retry = payload.clone();
                retry["model"] = json!(tts_model);
                retry["voice"] = json!(DEFAULT_VOICE);
                if let Ok(retry_res) = post(retry).await {
                    if retry_res.status().is_success() {
                        return response_to_base64(retry_res, &fallback_format(params)).await;
                    }
                }
            }
            return Err(TtsError::plain(if err_text.is_empty() {
                "Upstream error (400)".to_string()
            } else {
                err_text
            }));
        }

        if !res.status().is_success() {
            return Err(throw_upstream_error(res).await);
        }
        response_to_base64(res, &fallback_format(params)).await
    }

    fn fallback_format(params: &Params) -> String {
        if params.response_format.is_empty() {
            "wav".to_string()
        } else {
            params.response_format.clone()
        }
    }

    fn strip_host(raw: &str) -> String {
        let trimmed = raw.trim_end_matches('/');
        let trimmed = trimmed.strip_suffix("/v1/audio/speech").unwrap_or(trimmed);
        let trimmed = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
        trimmed.to_string()
    }

    /// The source turns a refused connection into a message naming the host.
    fn connect_error(err: reqwest::Error, host: &str) -> TtsError {
        if err.is_connect() || err.to_string().contains("fetch failed") {
            return TtsError::plain(format!(
                "Cannot connect to Ollama at {host}. Please ensure Ollama is running (e.g. 'ollama serve')."
            ));
        }
        TtsError::plain(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> Vec<String> {
        vec!["tts_models/multilingual".into(), "kokoro".into()]
    }

    #[test]
    fn parse_model_voice_prefers_known_model_then_last_slash() {
        // `_base.js:30` — a known id (longest first) wins, then the last slash.
        assert_eq!(
            parse_model_voice("kokoro/af_heart", "", "", &known()),
            ("kokoro".into(), "af_heart".into())
        );
        assert_eq!(
            parse_model_voice("tts_models/multilingual/x", "", "", &known()),
            ("tts_models/multilingual".into(), "x".into())
        );
        assert_eq!(
            parse_model_voice("vendor/model/voice", "def", "v", &[]),
            ("vendor/model".into(), "voice".into())
        );
        assert_eq!(
            parse_model_voice("alloy", "gpt-4o-mini-tts", "", &[]),
            ("gpt-4o-mini-tts".into(), "alloy".into())
        );
        assert_eq!(
            parse_model_voice("", "def", "v", &known()),
            ("def".into(), "v".into())
        );
    }

    #[test]
    fn pcm_to_wav_wraps_in_a_44_byte_riff_header() {
        let wav = pcm_to_wav(&[0u8; 8]);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + 8);
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            24000
        );
    }

    #[test]
    fn gemini_prompt_keeps_an_existing_instruction() {
        assert_eq!(
            gemini::build_prompt("Say in Spanish: hola", ""),
            "Say in Spanish: hola"
        );
        assert_eq!(
            gemini::build_prompt("hola", "Spanish"),
            "Say in Spanish: hola"
        );
        assert_eq!(gemini::build_prompt("hola", ""), "Say: hola");
    }

    #[test]
    fn google_clean_text_spells_breaks_as_periods() {
        // `googleTts.js:27` — punctuation the RPC rejects becomes a space.
        assert_eq!(google_tts::clean_text("a, b (c)"), "a. b  c ");
    }

    #[test]
    fn credentialed_set_matches_the_oracle_filter() {
        for provider in [
            "openai",
            "openrouter",
            "gemini",
            "xiaomi-mimo",
            "selfhosted-tts",
            "ollama-local",
            "elevenlabs",
            "inworld",
            "nvidia",
            "cartesia",
            "playht",
            "minimax",
            "minimax-cn",
            "fish-audio",
            "aws-polly",
        ] {
            assert!(crate::routes::tts::is_credentialed(provider), "{provider}");
        }
        for provider in [
            "edge-tts",
            "local-device",
            "google-tts",
            "coqui",
            "tortoise",
        ] {
            assert!(!crate::routes::tts::is_credentialed(provider), "{provider}");
        }
    }
}
