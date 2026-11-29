//! Codex OAuth transcription — the port of `open-sse/handlers/codexStt.js` and
//! `open-sse/handlers/codexSttAudio.js`.
//!
//! The lane is narrow on purpose: one fixed ChatGPT endpoint, an OAuth access
//! token (an API key is refused), a bounded audio file converted to 24 kHz mono
//! PCM16 WAV through `ffmpeg`, and at most two concurrent transcriptions.
//!
//! # Security notes
//!
//! * The endpoint is fixed (`codex.sttConfig.baseUrl`); a connection URL override
//!   is never honoured — issuing a ChatGPT OAuth token to an attacker-chosen host
//!   would leak it.
//! * The access token and account id must be printable ASCII (no header/newline
//!   injection), and the account id is capped at 256 chars.
//! * The file is bounded at 25 MiB before `ffmpeg` runs and the converted PCM is
//!   bounded at 120 seconds, so a decompression bomb cannot exhaust memory.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use serde_json::Value;

use super::multipart::Form;
use super::{AdapterError, SttResponse};

/// `MAX_AUDIO_BYTES = 25 * 1024 * 1024`.
const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;
/// `MAX_AUDIO_SECONDS = 120`.
const MAX_AUDIO_SECONDS: u64 = 120;
/// `MAX_PCM_BYTES = MAX_AUDIO_SECONDS * 24000 * 2`.
const MAX_PCM_BYTES: usize = (MAX_AUDIO_SECONDS as usize) * 24000 * 2;

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// `active` is process-wide in the source; a tiny RAII slot reproduces it.
struct Slot;

impl Slot {
    fn acquire() -> Option<Slot> {
        if ACTIVE.fetch_add(1, Ordering::SeqCst) >= 2 {
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

fn codex_endpoint() -> String {
    static ENDPOINT: OnceLock<String> = OnceLock::new();
    ENDPOINT
        .get_or_init(|| {
            provider_registry::media_config("codex")
                .and_then(|c| {
                    c.get("sttConfig")?
                        .get("baseUrl")?
                        .as_str()
                        .map(String::from)
                })
                .unwrap_or_else(|| "https://chatgpt.com/backend-api/transcribe".to_string())
        })
        .clone()
}

fn codex_user_agent() -> String {
    provider_registry::provider_config("codex")
        .and_then(|c| {
            c.pointer("/headers/User-Agent")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_else(|| "codex_cli_rs/0.167.1".to_string())
}

/// `transcribeCodex({formData, credentials, ...})`.
pub async fn run(
    form: &Form,
    creds: Option<&Value>,
    _token: Option<&str>,
    _auth_header: &str,
) -> Result<SttResponse, AdapterError> {
    let fail = |status: u16, message: &str| Err((status, message.to_string()));

    let creds = creds.ok_or((401, "A valid Codex OAuth account is required".to_string()))?;
    let account = creds
        .get("providerSpecificData")
        .cloned()
        .unwrap_or(Value::Null);
    let account_id = ["workspaceId", "chatgptAccountId", "accountId"]
        .iter()
        .find_map(|k| account.get(*k).and_then(Value::as_str))
        .map(str::to_string);
    let access_token = creds.get("accessToken").and_then(Value::as_str);
    let auth_type = creds.get("authType").and_then(Value::as_str);

    let Some(access_token) =
        access_token.filter(|t| !t.is_empty() && t.bytes().all(|b| (0x21..=0x7e).contains(&b)))
    else {
        return fail(401, "A valid Codex OAuth account is required");
    };
    let Some(account_id) = account_id.filter(|a| {
        !a.is_empty() && a.len() <= 256 && a.bytes().all(|b| (0x21..=0x7e).contains(&b))
    }) else {
        return fail(401, "A valid Codex OAuth account is required");
    };
    if auth_type != Some("oauth") {
        return fail(401, "A valid Codex OAuth account is required");
    }

    // Field whitelist + duplicate check (`codexStt.js:51-58`).
    for name in form
        .entries()
        .map(|(k, _)| k.to_string())
        .collect::<Vec<_>>()
    {
        if ![
            "model",
            "file",
            "response_format",
            "language",
            "prompt",
            "temperature",
        ]
        .contains(&name.as_str())
            || form.count(&name) != 1
        {
            return fail(400, "Unsupported or duplicate form field");
        }
    }
    let format = form
        .text("response_format")
        .unwrap_or_else(|| "json".into());
    if !["json", "text"].contains(&format.as_str()) {
        return fail(400, "Only json and text response formats are supported");
    }
    for key in ["language", "prompt", "temperature"] {
        if form.has(key) && form.text(key).is_some_and(|v| !v.is_empty()) {
            return fail(
                400,
                &format!("{key} is not supported by Codex transcription"),
            );
        }
    }
    let Some(file) = form.file("file") else {
        return fail(400, "A non-empty audio file is required");
    };
    if file.size() == 0 {
        return fail(400, "A non-empty audio file is required");
    }
    if file.size() > MAX_AUDIO_BYTES {
        return fail(413, "Audio exceeds 25 MiB");
    }

    let Some(_slot) = Slot::acquire() else {
        return fail(503, "Transcription capacity reached");
    };

    // `convertAudio` — ffmpeg to 24 kHz mono PCM16 (bounded), then a WAV header.
    let wav = match convert_audio(&file.bytes).await {
        Ok(wav) => wav,
        Err(e) => return Err(e),
    };

    let boundary = format!("----5router-codex-{}", db_repos::new_id());
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let client = reqwest::Client::new();
    let response = client
        .post(codex_endpoint())
        .header("Authorization", format!("Bearer {access_token}"))
        .header("ChatGPT-Account-Id", account_id)
        .header("User-Agent", codex_user_agent())
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .header("Content-Length", body.len().to_string())
        .body(body)
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await;

    let response = match response {
        Ok(r) => r,
        Err(e) => {
            let status = if e.is_timeout() { 504 } else { 502 };
            return Err((status, "Codex transcription failed".into()));
        }
    };
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let status = if (400..=599).contains(&status) {
            status
        } else {
            502
        };
        return fail(status, "Codex transcription failed");
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| (502, "Codex transcription failed".to_string()))?;
    // `readBounded(response.body, 1 MiB, …, 502)`.
    if bytes.len() > 1024 * 1024 {
        return fail(502, "Body exceeds size limit");
    }
    let data: Value = serde_json::from_slice(&bytes)
        .map_err(|_| (502, "Invalid transcription response".to_string()))?;
    let Some(text) = data.get("text").and_then(Value::as_str) else {
        return fail(502, "Invalid transcription response");
    };
    if text.len() > 250_000 {
        return fail(502, "Invalid transcription response");
    }

    if format == "text" {
        Ok(SttResponse::text(text.to_string()))
    } else {
        Ok(SttResponse::json(serde_json::json!({ "text": text })))
    }
}

/// `convertAudio(file, signal)` — write the input to a temp file, run `ffmpeg`
/// with a protocol/format allow-list, and bound the output.
async fn convert_audio(input_bytes: &[u8]) -> Result<Vec<u8>, AdapterError> {
    let dir = std::env::temp_dir().join(format!("5router-codex-stt-{}", db_repos::new_id()));
    std::fs::create_dir_all(&dir).map_err(|_| (504, "Audio conversion timed out".to_string()))?;
    let input = dir.join("input");
    let write = || std::fs::write(&input, input_bytes);
    if write().is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err((504, "Audio conversion timed out".into()));
    }

    let mut child = tokio::process::Command::new("ffmpeg");
    child
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-threads",
            "1",
            "-protocol_whitelist",
            "file,pipe",
            "-format_whitelist",
            "wav,mp3,mov,matroska,webm,ogg,flac,aac",
            "-i",
        ])
        .arg(&input)
        .args([
            "-map",
            "0:a:0",
            "-vn",
            "-t",
            &format!("{}.01", MAX_AUDIO_SECONDS),
            "-threads",
            "1",
            "-ac",
            "1",
            "-ar",
            "24000",
            "-c:a",
            "pcm_s16le",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());

    let output = tokio::time::timeout(std::time::Duration::from_secs(15), child.output()).await;
    let _ = std::fs::remove_dir_all(&dir);

    let output = match output {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => {
            let status = if e.kind() == std::io::ErrorKind::NotFound {
                503
            } else {
                504
            };
            let message = if status == 503 {
                "ffmpeg is required for transcription"
            } else {
                "Audio conversion timed out"
            };
            return Err((status, message.into()));
        }
        Err(_) => return Err((504, "Audio conversion timed out".into())),
    };

    let pcm = output.stdout;
    if pcm.len() > MAX_PCM_BYTES {
        return Err((
            400,
            format!("Audio duration exceeds {MAX_AUDIO_SECONDS} seconds"),
        ));
    }
    if !output.status.success() || pcm.is_empty() {
        return Err((400, "Invalid or unsupported audio".into()));
    }

    // A 44-byte RIFF/WAVE header in front of the PCM payload.
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&0u32.to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&24000u32.to_le_bytes());
    wav.extend_from_slice(&48000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(&pcm);
    // Fix the RIFF size now that the data chunk length is known.
    let riff_size = (wav.len() - 8) as u32;
    wav[4..8].copy_from_slice(&riff_size.to_le_bytes());
    Ok(wav)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_and_user_agent_come_from_the_registry() {
        assert!(codex_endpoint().contains("chatgpt.com"));
        assert!(codex_user_agent().starts_with("codex_cli_rs/"));
    }

    #[test]
    #[cfg(unix)]
    fn converts_real_wav_to_mono_24k_pcm16() {
        // A 16-bit stereo 48 kHz WAV is the shape a browser records; ffmpeg
        // must downmix it to mono 24 kHz and the header must say so.
        let sample_rate = 48_000u32;
        let frames = 4_800u32; // 100 ms
        let pcm: Vec<u8> = (0..frames)
            .flat_map(|i| {
                let s = ((i as f32) * 0.01).sin();
                let v = (s * 8000.0) as i16;
                [v.to_le_bytes(), v.to_le_bytes()]
            })
            .flatten()
            .collect();
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((36 + pcm.len()) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(&pcm);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let out = rt
            .block_on(convert_audio(&wav))
            .expect("conversion succeeds");
        assert_eq!(&out[0..4], b"RIFF");
        assert_eq!(&out[8..12], b"WAVE");
        // Audio format 1 (PCM), 1 channel, 24000 Hz, 16 bit.
        assert_eq!(u16::from_le_bytes([out[20], out[21]]), 1);
        assert_eq!(u16::from_le_bytes([out[22], out[23]]), 1);
        assert_eq!(
            u32::from_le_bytes([out[24], out[25], out[26], out[27]]),
            24000
        );
        assert_eq!(u16::from_le_bytes([out[34], out[35]]), 16);
        // The RIFF size covers the whole file.
        let riff = u32::from_le_bytes([out[4], out[5], out[6], out[7]]) as usize;
        assert_eq!(riff + 8, out.len());
    }

    #[test]
    fn slot_caps_concurrency_at_two() {
        let a = Slot::acquire().expect("first");
        let b = Slot::acquire().expect("second");
        assert!(Slot::acquire().is_none(), "third is refused");
        drop(a);
        assert!(Slot::acquire().is_some(), "a freed slot is reusable");
        drop(b);
    }
}
