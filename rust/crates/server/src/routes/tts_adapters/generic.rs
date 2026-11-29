//! `open-sse/handlers/ttsProviders/genericFormats.js` — config-driven TTS.
//!
//! `synthesizeViaConfig` picks a handler by `ttsConfig.format`; each receives
//! `{ baseUrl, apiKey, text, modelId, voiceId }` and returns `{base64, format}`.
//! A provider whose format has no handler (e.g. `aws-polly`) yields `None`, and
//! the route answers the source's 400.

use serde_json::{json, Value};

use super::{b64, response_to_base64, throw_upstream_error, Audio, Result, TtsError};

pub struct HandlerInput<'a> {
    pub base_url: &'a str,
    pub api_key: Option<&'a str>,
    pub text: &'a str,
    pub model_id: &'a str,
    pub voice_id: &'a str,
}

/// `FORMAT_HANDLERS[format]` exists?
pub fn handler(format: &str) -> bool {
    matches!(
        format,
        "hyperbolic"
            | "deepgram"
            | "nvidia-tts"
            | "huggingface-tts"
            | "inworld"
            | "cartesia"
            | "playht"
            | "coqui"
            | "tortoise"
            | "openai"
            | "minimax-tts"
            | "fish-audio"
    )
}

/// `FORMAT_HANDLERS[format]` — `None` when the format has none.
pub async fn run(
    client: &reqwest::Client,
    format: &str,
    input: &HandlerInput<'_>,
) -> Option<Result<Audio>> {
    Some(match format {
        "hyperbolic" => hyperbolic(client, input).await,
        "deepgram" => deepgram(client, input).await,
        "nvidia-tts" => nvidia(client, input).await,
        "huggingface-tts" => huggingface(client, input).await,
        "inworld" => inworld(client, input).await,
        "cartesia" => cartesia(client, input).await,
        "playht" => playht(client, input).await,
        "coqui" => coqui(client, input).await,
        "tortoise" => tortoise(client, input).await,
        "openai" => openai_compat(client, input).await,
        "minimax-tts" => minimax(client, input).await,
        "fish-audio" => fish_audio(client, input).await,
        _ => return None,
    })
}

fn post(client: &reqwest::Client, url: &str, body: &Value) -> reqwest::RequestBuilder {
    client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(body)
}

fn bearer(req: reqwest::RequestBuilder, api_key: Option<&str>) -> reqwest::RequestBuilder {
    match api_key {
        Some(key) => req.bearer_auth(key),
        None => req,
    }
}

async fn send(req: reqwest::RequestBuilder) -> Result<reqwest::Response> {
    let res = req
        .send()
        .await
        .map_err(|e| TtsError::plain(e.to_string()))?;
    if !res.status().is_success() {
        return Err(throw_upstream_error(res).await);
    }
    Ok(res)
}

fn or_default<'v>(value: &'v str, default: &'v str) -> &'v str {
    if value.is_empty() {
        default
    } else {
        value
    }
}

async fn hyperbolic(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    let req = bearer(
        post(client, input.base_url, &json!({"text": input.text})),
        input.api_key,
    );
    let data: Value = send(req)
        .await?
        .json()
        .await
        .map_err(|e| TtsError::plain(e.to_string()))?;
    let audio = data
        .get("audio")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok((audio, "mp3".to_string()))
}

async fn deepgram(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    let mut url =
        reqwest::Url::parse(input.base_url).map_err(|e| TtsError::plain(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("model", or_default(input.model_id, "aura-asteria-en"));
    let req = client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Token {}", input.api_key.unwrap_or("")),
        )
        .json(&json!({"text": input.text}));
    response_to_base64(send(req).await?, "mp3").await
}

async fn nvidia(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    let req = bearer(
        post(
            client,
            input.base_url,
            &json!({
                "input": {"text": input.text},
                "voice": or_default(input.voice_id, "default"),
                "model": input.model_id,
            }),
        ),
        input.api_key,
    );
    response_to_base64(send(req).await?, "wav").await
}

async fn huggingface(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    // Trust boundary: the id names a path segment on the registry host.
    if input.model_id.is_empty() || input.model_id.contains("..") {
        return Err(TtsError::plain("Invalid HuggingFace model ID"));
    }
    let url = format!("{}/{}", input.base_url, input.model_id);
    let req = bearer(
        post(client, &url, &json!({"inputs": input.text})),
        input.api_key,
    );
    response_to_base64(send(req).await?, "wav").await
}

async fn fish_audio(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    let mut body = json!({"text": input.text, "format": "mp3"});
    if !input.voice_id.is_empty() {
        body["reference_id"] = json!(input.voice_id);
    }
    let req = bearer(
        post(client, input.base_url, &body)
            .header("model", or_default(input.model_id, "s2.1-pro-free")),
        input.api_key,
    );
    response_to_base64(send(req).await?, "mp3").await
}

async fn inworld(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    let req = client
        .post(input.base_url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Basic {}", input.api_key.unwrap_or("")),
        )
        .json(&json!({
            "text": input.text,
            "voiceId": or_default(input.voice_id, "Alex"),
            "modelId": or_default(input.model_id, "inworld-tts-1.5-mini"),
            "audioConfig": {"audioEncoding": "MP3"},
        }));
    let data: Value = send(req)
        .await?
        .json()
        .await
        .map_err(|e| TtsError::plain(e.to_string()))?;
    match data.get("audioContent").and_then(Value::as_str) {
        Some(audio) if !audio.is_empty() => Ok((audio.to_string(), "mp3".to_string())),
        _ => Err(TtsError::plain("Inworld TTS returned no audio")),
    }
}

async fn cartesia(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    let mut body = json!({
        "model_id": or_default(input.model_id, "sonic-2"),
        "transcript": input.text,
        "output_format": {"container": "mp3", "bit_rate": 128000, "sample_rate": 44100},
    });
    if !input.voice_id.is_empty() {
        body["voice"] = json!({"mode": "id", "id": input.voice_id});
    }
    let req = client
        .post(input.base_url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header("X-API-Key", input.api_key.unwrap_or(""))
        .header("Cartesia-Version", "2024-06-10")
        .json(&body);
    response_to_base64(send(req).await?, "mp3").await
}

async fn playht(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    // PlayHT's key is `userId:apiKey`; a bare key becomes the bearer token.
    let raw_key = input.api_key.unwrap_or("");
    let (user_id, bearer_value) = match raw_key.split_once(':') {
        Some((user, key)) => (user, key),
        None => ("", raw_key),
    };
    let req = client
        .post(input.base_url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "audio/mpeg")
        .header("X-USER-ID", user_id)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {bearer_value}"))
        .json(&json!({
            "text": input.text,
            "voice": or_default(
                input.voice_id,
                "s3://voice-cloning-zero-shot/d9ff78ba-d016-47f6-b0ef-dd630f59414e/female-cs/manifest.json",
            ),
            "voice_engine": or_default(input.model_id, "PlayDialog"),
            "output_format": "mp3",
            "speed": 1,
        }));
    response_to_base64(send(req).await?, "mp3").await
}

async fn coqui(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    let mut body = json!({"text": input.text});
    if !input.voice_id.is_empty() {
        body["speaker_id"] = json!(input.voice_id);
    }
    response_to_base64(send(post(client, input.base_url, &body)).await?, "wav").await
}

async fn tortoise(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    let body = json!({"text": input.text, "voice": or_default(input.voice_id, "random")});
    response_to_base64(send(post(client, input.base_url, &body)).await?, "wav").await
}

async fn openai_compat(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    let req = bearer(
        post(
            client,
            input.base_url,
            &json!({
                "model": input.model_id,
                "input": input.text,
                "voice": or_default(input.voice_id, "alloy"),
                "response_format": "mp3",
                "speed": 1.0,
            }),
        ),
        input.api_key,
    );
    response_to_base64(send(req).await?, "mp3").await
}

/// MiniMax answers hex-encoded audio inside a `base_resp` envelope.
async fn minimax(client: &reqwest::Client, input: &HandlerInput<'_>) -> Result<Audio> {
    let req = bearer(
        post(
            client,
            input.base_url,
            &json!({
                "model": or_default(input.model_id, "speech-2.8-hd"),
                "text": input.text,
                "stream": false,
                "language_boost": "auto",
                "output_format": "hex",
                "voice_setting": {
                    "voice_id": or_default(input.voice_id, "English_expressive_narrator"),
                    "speed": 1,
                    "vol": 1,
                    "pitch": 0,
                },
                "audio_setting": {
                    "sample_rate": 32000,
                    "bitrate": 128000,
                    "format": "mp3",
                    "channel": 1,
                },
            }),
        ),
        input.api_key,
    );
    let res = req
        .send()
        .await
        .map_err(|e| TtsError::plain(e.to_string()))?;
    let ok = res.status().is_success();
    let raw = res.text().await.unwrap_or_default();
    let data: Value = serde_json::from_str(&raw).unwrap_or(json!({}));
    let base_resp = data.get("base_resp").or_else(|| data.get("baseResp"));
    let status_code = base_resp
        .and_then(|b| b.get("status_code").or_else(|| b.get("statusCode")))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let status_message = base_resp
        .and_then(|b| b.get("status_msg").or_else(|| b.get("statusMsg")))
        .and_then(Value::as_str)
        .or_else(|| data.get("message").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    if !ok {
        return Err(TtsError::plain(if !status_message.is_empty() {
            status_message
        } else if !raw.is_empty() {
            raw
        } else {
            "MiniMax TTS error".to_string()
        }));
    }
    if status_code != 0 {
        return Err(TtsError::plain(if status_message.is_empty() {
            "MiniMax TTS upstream error".to_string()
        } else {
            status_message
        }));
    }
    let audio = data
        .pointer("/data/audio")
        .and_then(Value::as_str)
        .unwrap_or("");
    let decoded = hex_to_base64(audio)?;
    let format = data
        .pointer("/extra_info/audio_format")
        .or_else(|| data.pointer("/extraInfo/audioFormat"))
        .and_then(Value::as_str)
        .unwrap_or("mp3");
    Ok((decoded, format.to_string()))
}

fn hex_to_base64(hex: &str) -> Result<String> {
    let clean = hex.trim();
    if clean.is_empty() {
        return Err(TtsError::plain("MiniMax TTS returned no audio"));
    }
    if !clean.len().is_multiple_of(2) || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(TtsError::plain("MiniMax TTS returned invalid audio"));
    }
    let mut bytes = Vec::with_capacity(clean.len() / 2);
    let raw = clean.as_bytes();
    for pair in raw.chunks(2) {
        let hi = (pair[0] as char).to_digit(16).unwrap_or(0) as u8;
        let lo = (pair[1] as char).to_digit(16).unwrap_or(0) as u8;
        bytes.push(hi << 4 | lo);
    }
    Ok(b64(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimax_hex_rules() {
        assert!(hex_to_base64("").is_err());
        assert!(hex_to_base64("abc").is_err());
        assert!(hex_to_base64("zz").is_err());
        assert_eq!(hex_to_base64("494433").unwrap(), "SUQz");
    }

    #[test]
    fn unknown_format_has_no_handler() {
        // `aws-polly` has no handler in the source map; the special formats are
        // dispatched before the generic table is consulted.
        for format in ["aws-polly", "openai-speech", "gemini-tts", "edge-tts"] {
            assert!(!handler(format), "{format} must have no generic handler");
        }
        for format in ["minimax-tts", "openai", "fish-audio"] {
            assert!(handler(format), "{format} must have a handler");
        }
    }
}
