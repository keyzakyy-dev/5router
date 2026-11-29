//! Gemini Live realtime STT — the port of `open-sse/handlers/geminiLiveStt.js`.
//!
//! The REST `generateContent` path transcribes a whole file inline; the Live
//! `:bidiGenerateContent` WebSocket is its streaming counterpart. Audio goes up
//! as `realtimeInput.mediaChunks` frames and the server pushes incremental
//! `serverContent.inputTranscription` deltas back.
//!
//! Dispatch is by the model's transport marker (`gemini-live`), never a
//! hardcoded model id: the registry entry and a custom model both carry it.
//!
//! Lifecycle: one socket, a setup ack bound (`setup_timeout_ms`), a turn bound
//! (`turn_timeout_ms`), a 300 s ceiling, and one `goAway` rotation with a
//! byte-offset resume. Text accumulates only over non-blank deltas and ends on
//! `turnComplete` (or a graceful close with a partial transcript).

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

use super::multipart::{FilePart, Form};
use super::{AdapterError, SttResponse};

const SETUP_TIMEOUT_MS: u64 = 10_000;
const TURN_TIMEOUT_MS: u64 = 60_000;
const MAX_TIMEOUT_MS: u64 = 300_000;
const CHUNK_BYTES: usize = 16_384;
const GOAWAY_RECONNECTS: u8 = 1;

/// REST base (`https://host/v1beta/models`) → Live WS base
/// (`wss://host/ws/api/v1beta/models`) + `bidiGenerateContent`.
fn live_ws_url(base_url: &str, model: &str, token: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(base_url).ok()?;
    url.set_scheme("wss").ok()?;
    if !url.path().starts_with("/ws/") {
        let path = format!("/ws/api{}", url.path());
        url.set_path(&path);
    }
    let base = url.to_string();
    let base = base.trim_end_matches('/');
    Some(format!(
        "{base}/{}:bidiGenerateContent?key={}",
        encode_uri_component(model),
        encode_uri_component(token)
    ))
}

/// `encodeURIComponent` — unreserved characters stay literal, everything else
/// percent-escapes. `Url::parse` handles the rest of the URL, so this only has
/// to survive a model id / key with RFC 3986 reserved characters.
fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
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
            | b')' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn first_string(form: &Form, key: &str) -> String {
    form.text(key)
        .map(|v| v.trim().to_string())
        .unwrap_or_default()
}

fn first_number(form: &Form, key: &str, fallback: u64) -> u64 {
    first_string(form, key)
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .map(|n| n.min(MAX_TIMEOUT_MS))
        .unwrap_or(fallback)
}

/// `transcribeGeminiLive({cfg, file, model, token, formData, mimeType})`.
pub async fn run(
    base_url: &str,
    form: &Form,
    file: &FilePart,
    model: &str,
    token: Option<&str>,
) -> Result<SttResponse, AdapterError> {
    let buf = file.bytes.clone();
    if buf.is_empty() {
        return Err((400, "Empty audio file".into()));
    }

    let instruction = {
        let prompt = first_string(form, "prompt");
        if prompt.is_empty() {
            "Transcribe the spoken audio verbatim.".to_string()
        } else {
            prompt
        }
    };
    let language = first_string(form, "language");
    let setup_timeout_ms = first_number(form, "setup_timeout_ms", SETUP_TIMEOUT_MS);
    let turn_timeout_ms = first_number(form, "turn_timeout_ms", TURN_TIMEOUT_MS);
    let instruction_override = first_string(form, "system_instruction");
    let system_text = if !instruction_override.is_empty() {
        instruction_override
    } else if !language.is_empty() {
        format!("{instruction} Language: {language}.")
    } else {
        instruction
    };

    let mime = super::adapters::resolve_audio_content_type(file);
    let ws_url = live_ws_url(base_url, model, token.unwrap_or_default())
        .ok_or_else(|| (400, "Invalid Gemini Live endpoint".to_string()))?;

    let outcome = tokio::time::timeout(
        std::time::Duration::from_millis(MAX_TIMEOUT_MS),
        session(
            &ws_url,
            buf,
            &mime,
            model,
            &system_text,
            setup_timeout_ms,
            turn_timeout_ms,
        ),
    )
    .await
    .map_err(|_| (504, "Gemini Live transcription timed out".to_string()))??;

    // `verbose_json` uses the raw deltas as `{id, text}` — no fabricated timings.
    let fmt = first_string(form, "response_format").to_ascii_lowercase();
    if fmt == "verbose_json" {
        let segments: Vec<Value> = outcome
            .chunks
            .iter()
            .enumerate()
            .map(|(id, text)| json!({"id": id, "text": text}))
            .collect();
        return Ok(SttResponse::json(json!({
            "text": outcome.text,
            "segments": segments,
        })));
    }
    Ok(SttResponse::json(json!({ "text": outcome.text })))
}

struct LiveOutcome {
    text: String,
    chunks: Vec<String>,
}

async fn session(
    ws_url: &str,
    buf: Vec<u8>,
    mime: &str,
    model: &str,
    system_text: &str,
    setup_timeout_ms: u64,
    turn_timeout_ms: u64,
) -> Result<LiveOutcome, AdapterError> {
    let mut text = String::new();
    let mut chunks: Vec<String> = Vec::new();
    let mut sent_bytes = 0usize;
    let mut go_away_reconnects = GOAWAY_RECONNECTS;

    // A bounded number of dials: the first socket plus one goAway rotation.
    let mut attempt = 0u8;
    loop {
        let (ws, _) = tokio_tungstenite::connect_async(ws_url)
            .await
            .map_err(|_| {
                (
                    502u16,
                    "Gemini Live websocket connection failed".to_string(),
                )
            })?;
        let (mut sink, mut stream) = ws.split();

        let setup = json!({
            "setup": {
                "model": format!("models/{model}"),
                "generationConfig": {
                    "responseModalities": ["TEXT"],
                    "inputAudioTranscription": {},
                },
                "systemInstruction": {"parts": [{"text": system_text}]},
            }
        });
        sink.send(Message::Text(setup.to_string().into()))
            .await
            .map_err(|_| {
                (
                    502,
                    "Gemini Live socket closed while streaming audio".to_string(),
                )
            })?;

        let mut audio_sent = false;
        let mut setup_bound =
            tokio::time::Instant::now() + std::time::Duration::from_millis(setup_timeout_ms);
        let mut turn_deadline: Option<tokio::time::Instant> = None;
        let mut rotate = false;

        loop {
            let deadline = turn_deadline.unwrap_or(setup_bound);
            let frame = tokio::time::timeout_at(deadline, stream.next()).await;
            let message = match frame {
                Err(_) => {
                    let message = if turn_deadline.is_some() {
                        "Gemini Live transcription timed out"
                    } else {
                        "Gemini Live timed out waiting for setupComplete"
                    };
                    return Err((504, message.to_string()));
                }
                Ok(None) => {
                    // Graceful close: a partial transcript wins over an error.
                    if text.trim().is_empty() {
                        return Err((
                            502,
                            "Gemini Live socket closed before completion".to_string(),
                        ));
                    }
                    return Ok(LiveOutcome { text, chunks });
                }
                Ok(Some(Err(_))) => {
                    return Err((502, "Gemini Live websocket connection failed".to_string()));
                }
                Ok(Some(Ok(message))) => message,
            };

            let payload = match message {
                Message::Text(t) => t.to_string(),
                Message::Binary(b) => String::from_utf8_lossy(&b).to_string(),
                Message::Close(_) => {
                    if text.trim().is_empty() {
                        return Err((
                            502,
                            "Gemini Live socket closed before completion".to_string(),
                        ));
                    }
                    return Ok(LiveOutcome { text, chunks });
                }
                _ => continue,
            };
            let Ok(frame) = serde_json::from_str::<Value>(&payload) else {
                continue;
            };

            if let Some(err) = frame.get("error") {
                let status = err.get("status").and_then(Value::as_str);
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let prefix = match status {
                    Some(s) => format!("Gemini Live error ({s})"),
                    None => "Gemini Live error".to_string(),
                };
                return Err((502, format!("{prefix}: {message}")));
            }

            if frame.get("goAway").is_some() {
                if go_away_reconnects == 0 || rotate {
                    // Budget spent: let the close path settle on the partial text.
                    continue;
                }
                go_away_reconnects -= 1;
                rotate = true;
                let _ = sink.send(Message::Close(None)).await;
                break;
            }

            let Some(sc) = frame.get("serverContent") else {
                continue;
            };

            let delta = sc
                .pointer("/inputTranscription/text")
                .and_then(Value::as_str)
                .unwrap_or("");
            // A padding-only frame must not make an empty run look partial.
            if !delta.trim().is_empty() {
                text.push_str(delta);
                chunks.push(delta.to_string());
            }

            let setup_complete = sc
                .get("setupComplete")
                .is_some_and(|v| v.as_bool().unwrap_or(true));
            if setup_complete && !audio_sent {
                audio_sent = true;
                turn_deadline = Some(
                    tokio::time::Instant::now() + std::time::Duration::from_millis(turn_timeout_ms),
                );
                setup_bound = turn_deadline.unwrap_or(setup_bound);
                // Stream every byte not yet sent, then the flushing text turn.
                for offset in (sent_bytes..buf.len()).step_by(CHUNK_BYTES) {
                    let end = (offset + CHUNK_BYTES).min(buf.len());
                    let data = base64::engine::general_purpose::STANDARD.encode(&buf[offset..end]);
                    let frame = json!({
                        "realtimeInput": {
                            "mediaChunks": [{"mimeType": mime, "data": data}]
                        }
                    });
                    if sink
                        .send(Message::Text(frame.to_string().into()))
                        .await
                        .is_err()
                    {
                        return Err((
                            502,
                            "Gemini Live socket closed while streaming audio".to_string(),
                        ));
                    }
                    sent_bytes = end;
                }
                let flush = json!({
                    "clientContent": {
                        "turns": [{"parts": [{"text": system_text}]}],
                        "turnComplete": true
                    }
                });
                let _ = sink.send(Message::Text(flush.to_string().into())).await;
                continue;
            }

            if sc
                .get("turnComplete")
                .is_some_and(|v| v.as_bool().unwrap_or(true))
            {
                let _ = sink.send(Message::Close(None)).await;
                return Ok(LiveOutcome { text, chunks });
            }
        }

        // A goAway rotation re-dials with the same URL; text and chunks survive,
        // and audio resumes from `sent_bytes`. The first socket is attempt 0.
        attempt += 1;
        if !rotate || attempt > GOAWAY_RECONNECTS {
            break;
        }
    }

    if text.trim().is_empty() {
        return Err((
            502,
            "Gemini Live socket closed before completion".to_string(),
        ));
    }
    Ok(LiveOutcome { text, chunks })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_url_rewrites_the_rest_base_to_the_bidi_endpoint() {
        let url = live_ws_url(
            "https://generativelanguage.googleapis.com/v1beta/models",
            "gemini-2.5-flash-native-audio-preview-09-17",
            "KEY",
        )
        .unwrap();
        assert!(url.starts_with("wss://generativelanguage.googleapis.com/ws/api/v1beta/models/"));
        assert!(url.ends_with(":bidiGenerateContent?key=KEY"));
        assert!(url.contains("gemini-2.5-flash-native-audio-preview-09-17"));
    }

    #[test]
    fn encode_uri_component_keeps_unreserved_and_escapes_the_rest() {
        assert_eq!(
            encode_uri_component("a-b_c.d!e~f*g'h(i)"),
            "a-b_c.d!e~f*g'h(i)"
        );
        assert_eq!(encode_uri_component("a/b c"), "a%2Fb%20c");
        assert_eq!(encode_uri_component("é"), "%C3%A9");
    }

    #[test]
    fn timeouts_clamp_to_the_ceiling_and_default_when_unparsable() {
        let form = super::super::multipart::parse(
            "multipart/form-data; boundary=B",
            b"--B\r\nContent-Disposition: form-data; name=\"setup_timeout_ms\"\r\n\r\n900000\r\n--B--\r\n",
        )
        .unwrap();
        assert_eq!(
            first_number(&form, "setup_timeout_ms", SETUP_TIMEOUT_MS),
            MAX_TIMEOUT_MS
        );
        assert_eq!(
            first_number(&form, "turn_timeout_ms", TURN_TIMEOUT_MS),
            TURN_TIMEOUT_MS
        );
    }
}
