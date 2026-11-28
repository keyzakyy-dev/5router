//! `/api/media-providers/tts/*` (ADR-133) — the shared TTS voice picker's data
//! endpoints.
//!
//! | JS | Rust |
//! |---|---|
//! | `media-providers/tts/voices/route.js` | [`router`] `GET /tts/voices` |
//! | `media-providers/tts/deepgram/voices` | [`router`] |
//! | `media-providers/tts/elevenlabs/voices` | [`router`] |
//! | `media-providers/tts/elevenlabs/models` | [`router`] |
//! | `media-providers/tts/inworld/voices` | [`router`] |
//! | `media-providers/tts/minimax/voices` | [`router`] |
//!
//! Shapes are the source's: `{ voices, languages, byLang }` for the grouped
//! endpoints (`{ voices }` when `?lang=` is given) and `{ models, source }` for
//! the ElevenLabs model list.
//!
//! # Security note
//!
//! Every upstream call uses the API key from a **stored** connection, never one
//! from the request (the one exception is the ElevenLabs `?apiKey=` the source
//! also accepts, which is used for that call only and never persisted). Keys are
//! not echoed in any response.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/media-providers/tts/voices", get(voices))
        .route(
            "/api/media-providers/tts/deepgram/voices",
            get(deepgram_voices),
        )
        .route(
            "/api/media-providers/tts/elevenlabs/voices",
            get(elevenlabs_voices),
        )
        .route(
            "/api/media-providers/tts/elevenlabs/models",
            get(elevenlabs_models),
        )
        .route(
            "/api/media-providers/tts/inworld/voices",
            get(inworld_voices),
        )
        .route(
            "/api/media-providers/tts/minimax/voices",
            get(minimax_voices),
        )
}

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// The first active connection's API key for `provider`.
fn api_key_for(state: &AppState, provider: &str) -> Option<String> {
    let conns = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some(provider),
            is_active: Some(true),
        },
    )
    .ok()?;
    conns
        .iter()
        .find_map(|c| c.get("apiKey").and_then(Value::as_str).map(String::from))
        .filter(|k| !k.is_empty())
}

fn lang_name(code: &str) -> String {
    match code {
        "en" => "English",
        "vi" => "Vietnamese",
        "es" => "Spanish",
        "fr" => "French",
        "de" => "German",
        "ja" => "Japanese",
        "ko" => "Korean",
        "zh" => "Chinese",
        "pt" => "Portuguese",
        "it" => "Italian",
        "ru" => "Russian",
        "ar" => "Arabic",
        "hi" => "Hindi",
        "th" => "Thai",
        "id" => "Indonesian",
        "nl" => "Dutch",
        "pl" => "Polish",
        "tr" => "Turkish",
        other => other,
    }
    .to_string()
}

/// Group voices by their `lang` and sort the language list by display name, the
/// shape every grouped endpoint returns.
fn group_by_lang(voices: Vec<Value>, lang_filter: Option<&str>) -> Value {
    if let Some(lang) = lang_filter {
        let filtered: Vec<Value> = voices
            .into_iter()
            .filter(|v| v.get("lang").and_then(Value::as_str) == Some(lang))
            .collect();
        return json!({ "voices": filtered });
    }
    let mut by_lang: Map<String, Value> = Map::new();
    for voice in &voices {
        let Some(lang) = voice.get("lang").and_then(Value::as_str) else {
            continue;
        };
        let entry = by_lang
            .entry(lang.to_string())
            .or_insert_with(|| json!({ "code": lang, "name": lang_name(lang), "voices": [] }));
        if let Some(list) = entry.get_mut("voices").and_then(Value::as_array_mut) {
            list.push(voice.clone());
        }
    }
    let mut languages: Vec<Value> = by_lang.values().cloned().collect();
    languages.sort_by(|a, b| {
        a.get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .cmp(b.get("name").and_then(Value::as_str).unwrap_or(""))
    });
    json!({ "voices": voices, "languages": languages, "byLang": Value::Object(by_lang) })
}

#[derive(serde::Deserialize, Default)]
struct VoicesQuery {
    provider: Option<String>,
    lang: Option<String>,
    #[serde(rename = "apiKey")]
    api_key: Option<String>,
    #[serde(rename = "voice_type")]
    voice_type: Option<String>,
}

/// The shared voice-listing entry the `/v1/audio/voices` route reuses.
pub async fn list_voices(
    state: &AppState,
    provider: &str,
    lang: Option<&str>,
) -> Result<Value, String> {
    match provider {
        "edge-tts" => Ok(group_by_lang(
            normalize_edge(fetch_edge_tts(&state.http).await?),
            lang,
        )),
        "local-device" => Ok(group_by_lang(normalize_local(local_device_voices()?), lang)),
        "elevenlabs" => {
            let key = api_key_for(state, "elevenlabs").ok_or("ElevenLabs API key required")?;
            Ok(group_by_lang(
                normalize_eleven(fetch_elevenlabs(&state.http, &key).await?),
                lang,
            ))
        }
        other => Err(format!("Provider '{other}' does not support voice listing")),
    }
}

async fn voices(State(state): State<Arc<AppState>>, Query(q): Query<VoicesQuery>) -> Response {
    let provider = q.provider.clone().unwrap_or_else(|| "edge-tts".into());
    let lang = q.lang.as_deref().filter(|l| !l.is_empty());
    match provider.as_str() {
        "edge-tts" => match fetch_edge_tts(&state.http).await {
            Ok(raw) => Json(group_by_lang(normalize_edge(raw), lang)).into_response(),
            Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response(),
        },
        "local-device" => match crate::routes::media::local_device_voices() {
            Ok(raw) => Json(group_by_lang(normalize_local(raw), lang)).into_response(),
            Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response(),
        },
        "elevenlabs" => {
            let key = q
                .api_key
                .clone()
                .filter(|k| !k.is_empty())
                .or_else(|| api_key_for(&state, "elevenlabs"));
            let Some(key) = key else {
                return err_json(StatusCode::BAD_REQUEST, "ElevenLabs API key required");
            };
            match fetch_elevenlabs(&state.http, &key).await {
                Ok(raw) => Json(group_by_lang(normalize_eleven(raw), lang)).into_response(),
                Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response(),
            }
        }
        other => err_json(
            StatusCode::BAD_REQUEST,
            &format!("Provider '{other}' does not support voice listing"),
        ),
    }
}

async fn fetch_edge_tts(client: &reqwest::Client) -> Result<Value, String> {
    let res = client
        .get("https://speech.platform.bing.com/consumer/speech/synthesize/readaloud/voices/list?trustedclienttoken=6A5AA1D4EAFF4E9FB37E23D68491D6F4")
        .timeout(std::time::Duration::from_secs(20))
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await
        .map_err(|e| format!("Edge TTS voices fetch failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!(
            "Edge TTS voices fetch failed: {}",
            res.status().as_u16()
        ));
    }
    res.json().await.map_err(|e| e.to_string())
}

fn normalize_edge(raw: Value) -> Vec<Value> {
    raw.as_array()
        .map(|list| {
            list.iter()
                .map(|v| {
                    let locale = v.get("Locale").and_then(Value::as_str).unwrap_or("");
                    let parts: Vec<&str> = locale.split('-').collect();
                    let lang = parts.first().copied().unwrap_or("");
                    let country = parts.get(1).copied().unwrap_or("");
                    let short = v.get("ShortName").and_then(Value::as_str).unwrap_or("");
                    let friendly = v
                        .get("FriendlyName")
                        .and_then(Value::as_str)
                        .unwrap_or(short)
                        .trim_start_matches("Microsoft ")
                        .replace(" Online (Natural) - ", " (");
                    json!({
                        "id": short,
                        "name": friendly,
                        "locale": locale,
                        "lang": lang,
                        "country": country,
                        "langName": lang_name(lang),
                        "gender": v.get("Gender").cloned().unwrap_or(json!("")),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `fetchLocalDeviceVoices()` — the platform TTS voices via `say -v ?` / `espeak`.
pub fn local_device_voices() -> Result<Value, String> {
    // macOS: `say -v ?` prints `<name> <locale> # <comment>`.
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("say")
            .arg("-v")
            .arg("?")
            .output()
            .map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut list = Vec::new();
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let Some(name) = parts.next() else { continue };
            let Some(locale) = parts.next() else { continue };
            if !locale.contains('_') {
                continue;
            }
            let lang = locale.split('_').next().unwrap_or("");
            let country = locale.split('_').nth(1).unwrap_or("");
            list.push(json!({
                "id": name,
                "name": name,
                "locale": locale,
                "lang": lang,
                "country": country,
                "gender": "",
            }));
        }
        return Ok(Value::Array(list));
    }
    // Linux: `espeak-ng --voices`.
    let out = std::process::Command::new("espeak-ng")
        .arg("--voices")
        .output();
    if let Ok(out) = out {
        let text = String::from_utf8_lossy(&out.stdout);
        let mut list = Vec::new();
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let Some(lang) = cols.get(1) else { continue };
            let Some(name) = cols.get(3) else { continue };
            list.push(json!({
                "id": name,
                "name": name,
                "locale": lang.replace('-', "_"),
                "lang": lang.split('-').next().unwrap_or(""),
                "country": lang.split('-').nth(1).unwrap_or(""),
                "gender": cols.get(4).copied().unwrap_or(""),
            }));
        }
        if !list.is_empty() {
            return Ok(Value::Array(list));
        }
    }
    Err("No local TTS voices available on this platform".into())
}

fn normalize_local(raw: Value) -> Vec<Value> {
    raw.as_array()
        .map(|list| {
            list.iter()
                .map(|v| {
                    let lang = v.get("lang").and_then(Value::as_str).unwrap_or("");
                    let country = v.get("country").and_then(Value::as_str).unwrap_or("");
                    json!({
                        "id": v.get("id").cloned().unwrap_or(Value::Null),
                        "name": v.get("name").cloned().unwrap_or(Value::Null),
                        "locale": v.get("locale").and_then(Value::as_str).unwrap_or("").replace('_', "-"),
                        "lang": lang,
                        "country": country,
                        "langName": lang_name(lang),
                        "gender": v.get("gender").cloned().unwrap_or(json!("")),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn fetch_elevenlabs(client: &reqwest::Client, key: &str) -> Result<Value, String> {
    let res = client
        .get("https://api.elevenlabs.io/v1/voices")
        .timeout(std::time::Duration::from_secs(20))
        .header("xi-api-key", key)
        .send()
        .await
        .map_err(|e| format!("ElevenLabs voices fetch failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!(
            "ElevenLabs voices fetch failed: {}",
            res.status().as_u16()
        ));
    }
    res.json().await.map_err(|e| e.to_string())
}

fn normalize_eleven(raw: Value) -> Vec<Value> {
    raw.get("voices")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|v| {
                    let language = v
                        .pointer("/labels/language")
                        .and_then(Value::as_str)
                        .unwrap_or("en");
                    let lang = language.split('-').next().unwrap_or("en");
                    json!({
                        "id": v.get("voice_id").cloned().unwrap_or(Value::Null),
                        "name": v.get("name").cloned().unwrap_or(Value::Null),
                        "locale": language,
                        "lang": lang,
                        "country": "",
                        "langName": lang_name(lang),
                        "gender": v.pointer("/labels/gender").cloned().unwrap_or(json!("")),
                        "category": v.get("category").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn elevenlabs_voices(
    State(state): State<Arc<AppState>>,
    Query(q): Query<VoicesQuery>,
) -> Response {
    let key = q
        .api_key
        .clone()
        .filter(|k| !k.is_empty())
        .or_else(|| api_key_for(&state, "elevenlabs"));
    let Some(key) = key else {
        return err_json(StatusCode::BAD_REQUEST, "ElevenLabs API key required");
    };
    match fetch_elevenlabs(&state.http, &key).await {
        Ok(raw) => Json(group_by_lang(
            normalize_eleven(raw),
            q.lang.as_deref().filter(|l| !l.is_empty()),
        ))
        .into_response(),
        Err(e) => err_json(StatusCode::BAD_REQUEST, &e),
    }
}

/// The static fallback list, from `open-sse/config/ttsModels.js`.
fn elevenlabs_static_models() -> Vec<Value> {
    [
        ("eleven_multilingual_v2", "Eleven Multilingual v2"),
        ("eleven_turbo_v2_5", "Eleven Turbo v2.5"),
        ("eleven_flash_v2_5", "Eleven Flash v2.5"),
        ("eleven_monolingual_v1", "Eleven Monolingual v1"),
    ]
    .iter()
    .map(|(id, name)| json!({ "id": id, "name": name, "type": "tts" }))
    .collect()
}

async fn elevenlabs_models(State(state): State<Arc<AppState>>) -> Response {
    let fallback = json!({ "models": elevenlabs_static_models(), "source": "static" });
    let Some(key) = api_key_for(&state, "elevenlabs") else {
        return Json(fallback).into_response();
    };
    let res = state
        .http
        .get("https://api.elevenlabs.io/v1/models")
        .timeout(std::time::Duration::from_secs(20))
        .header("xi-api-key", &key)
        .send()
        .await;
    let Ok(res) = res else {
        return Json(fallback).into_response();
    };
    if !res.status().is_success() {
        return Json(fallback).into_response();
    }
    let Ok(data) = res.json::<Value>().await else {
        return Json(fallback).into_response();
    };
    let models: Vec<Value> = data
        .as_array()
        .map(|list| {
            list.iter()
                .filter(|m| m.get("can_do_text_to_speech") == Some(&Value::Bool(true)))
                .filter(|m| m.get("requires_alpha_access") != Some(&Value::Bool(true)))
                .map(|m| {
                    let id = m.get("model_id").and_then(Value::as_str).unwrap_or("");
                    json!({
                        "id": id,
                        "name": m.get("name").and_then(Value::as_str).unwrap_or(id),
                        "type": "tts",
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if models.is_empty() {
        Json(fallback).into_response()
    } else {
        Json(json!({ "models": models, "source": "live" })).into_response()
    }
}

async fn deepgram_voices(
    State(state): State<Arc<AppState>>,
    Query(q): Query<VoicesQuery>,
) -> Response {
    let Some(key) = api_key_for(&state, "deepgram") else {
        return err_json(StatusCode::BAD_REQUEST, "No Deepgram connection found");
    };
    let res = state
        .http
        .get("https://api.deepgram.com/v1/models")
        .timeout(std::time::Duration::from_secs(20))
        .header("Authorization", format!("Token {key}"))
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::BAD_GATEWAY, &e.to_string()),
    };
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        return err_json(
            StatusCode::BAD_GATEWAY,
            &format!(
                "Deepgram API {status}: {}",
                if text.is_empty() {
                    "Failed".into()
                } else {
                    text
                }
            ),
        );
    }
    let data: Value = res.json().await.unwrap_or_else(|_| json!({}));
    let mut voices = Vec::new();
    for model in data
        .get("tts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let canonical = model
            .get("canonical_name")
            .and_then(Value::as_str)
            .unwrap_or("");
        let langs: Vec<String> = model
            .get("languages")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .filter(|l: &Vec<String>| !l.is_empty())
            .unwrap_or_else(|| vec![canonical.rsplit('-').next().unwrap_or("en").to_string()]);
        let name = model
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(canonical);
        let gender = model
            .pointer("/metadata/tags")
            .and_then(Value::as_array)
            .and_then(|tags| {
                tags.iter().find_map(|t| match t.as_str() {
                    Some("masculine") | Some("feminine") => t.as_str().map(String::from),
                    _ => None,
                })
            })
            .unwrap_or_default();
        for lang in langs {
            voices.push(json!({
                "id": canonical,
                "name": name,
                "gender": gender,
                "lang": lang,
            }));
        }
    }
    Json(group_by_lang(
        voices,
        q.lang.as_deref().filter(|l| !l.is_empty()),
    ))
    .into_response()
}

async fn inworld_voices(
    State(state): State<Arc<AppState>>,
    Query(q): Query<VoicesQuery>,
) -> Response {
    let Some(key) = api_key_for(&state, "inworld") else {
        return err_json(StatusCode::BAD_REQUEST, "No Inworld connection found");
    };
    let res = state
        .http
        .get("https://api.inworld.ai/tts/v1/voices")
        .timeout(std::time::Duration::from_secs(20))
        .header("Authorization", format!("Basic {key}"))
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::BAD_GATEWAY, &e.to_string()),
    };
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        return err_json(
            StatusCode::BAD_GATEWAY,
            &format!(
                "Inworld API {status}: {}",
                if text.is_empty() {
                    "Failed".into()
                } else {
                    text
                }
            ),
        );
    }
    let data: Value = res.json().await.unwrap_or_else(|_| json!({}));
    let mut voices = Vec::new();
    for voice in data
        .get("voices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = voice.get("voiceId").and_then(Value::as_str).unwrap_or("");
        let name = voice
            .get("displayName")
            .and_then(Value::as_str)
            .unwrap_or(id);
        let gender = voice.get("gender").and_then(Value::as_str).unwrap_or("");
        let langs: Vec<String> = voice
            .get("languages")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .filter(|l: &Vec<String>| !l.is_empty())
            .unwrap_or_else(|| vec!["en".into()]);
        for lang in langs {
            voices.push(json!({ "id": id, "name": name, "gender": gender, "lang": lang }));
        }
    }
    Json(group_by_lang(
        voices,
        q.lang.as_deref().filter(|l| !l.is_empty()),
    ))
    .into_response()
}

async fn minimax_voices(
    State(state): State<Arc<AppState>>,
    Query(q): Query<VoicesQuery>,
) -> Response {
    let provider = if q.provider.as_deref() == Some("minimax-cn") {
        "minimax-cn"
    } else {
        "minimax"
    };
    let Some(key) = api_key_for(&state, provider) else {
        return err_json(
            StatusCode::BAD_REQUEST,
            &format!("No {provider} connection found"),
        );
    };
    let endpoint = if provider == "minimax-cn" {
        "https://api.minimaxi.com/v1/get_voice"
    } else {
        "https://api.minimax.io/v1/get_voice"
    };
    let voice_type = q.voice_type.clone().unwrap_or_else(|| "all".into());
    let res = state
        .http
        .post(endpoint)
        .timeout(std::time::Duration::from_secs(20))
        .bearer_auth(&key)
        .json(&json!({ "voice_type": voice_type }))
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::BAD_GATEWAY, &e.to_string()),
    };
    let status = res.status().as_u16();
    let ok = res.status().is_success();
    let text = res.text().await.unwrap_or_default();
    let data: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
    let base = data
        .get("base_resp")
        .or_else(|| data.get("baseResp"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let code = base
        .get("status_code")
        .or_else(|| base.get("statusCode"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let message = base
        .get("status_msg")
        .or_else(|| base.get("statusMsg"))
        .or_else(|| data.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !ok {
        return err_json(
            StatusCode::BAD_GATEWAY,
            &format!(
                "MiniMax API {status}: {}",
                if message.is_empty() {
                    text.clone()
                } else {
                    message.to_string()
                }
            ),
        );
    }
    if code != 0 {
        return err_json(
            StatusCode::BAD_GATEWAY,
            if message.is_empty() {
                "MiniMax voice API error"
            } else {
                message
            },
        );
    }
    let normalized = normalize_minimax(&data);
    let lang = q.lang.as_deref().filter(|l| !l.is_empty());
    if let Some(lang) = lang {
        let voices = normalized
            .get("byLang")
            .and_then(|b| b.get(lang))
            .and_then(|g| g.get("voices"))
            .cloned()
            .unwrap_or_else(|| json!([]));
        return Json(json!({ "voices": voices })).into_response();
    }
    Json(normalized).into_response()
}

/// `normalizeMiniMaxVoices(data)`.
pub fn normalize_minimax(data: &Value) -> Value {
    const GROUPS: &[(&str, &str)] = &[
        ("system_voice", "System"),
        ("voice_cloning", "Cloned"),
        ("voice_generation", "Generated"),
        ("music_generation", "Music"),
    ];
    let mut by_lang: Map<String, Value> = Map::new();
    let mut order: Vec<String> = Vec::new();
    for (key, label) in GROUPS {
        let Some(list) = data.get(*key).and_then(Value::as_array) else {
            continue;
        };
        for item in list {
            let id = item
                .get("voice_id")
                .or_else(|| item.get("voiceId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if id.is_empty() {
                continue;
            }
            let voice_name = item
                .get("voice_name")
                .or_else(|| item.get("voiceName"))
                .and_then(Value::as_str)
                .unwrap_or(id);
            let lang = if *key == "system_voice" {
                let head = id.split('_').next().unwrap_or("");
                if id.contains('_') && !head.is_empty() {
                    head.to_string()
                } else {
                    "Custom".to_string()
                }
            } else {
                "Custom".to_string()
            };
            let display = if *key == "system_voice" {
                voice_name.to_string()
            } else {
                format!("{voice_name} · {label}")
            };
            if !by_lang.contains_key(&lang) {
                order.push(lang.clone());
                by_lang.insert(
                    lang.clone(),
                    json!({ "code": lang, "name": lang, "voices": [] }),
                );
            }
            let entry = by_lang.get_mut(&lang).expect("just inserted");
            let list = entry
                .get_mut("voices")
                .and_then(Value::as_array_mut)
                .expect("array");
            if list
                .iter()
                .any(|v| v.get("id").and_then(Value::as_str) == Some(id))
            {
                continue;
            }
            list.push(json!({
                "id": id,
                "name": display,
                "lang": lang,
                "category": key,
            }));
        }
    }
    let mut languages: Vec<Value> = order
        .iter()
        .filter_map(|k| by_lang.get(k).cloned())
        .collect();
    languages.sort_by(|a, b| {
        let ac = a.get("code").and_then(Value::as_str).unwrap_or("");
        let bc = b.get("code").and_then(Value::as_str).unwrap_or("");
        // "Custom" sorts last; everything else by name.
        match (ac == "Custom", bc == "Custom") {
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            _ => ac.cmp(bc),
        }
    });
    for lang in languages.iter_mut() {
        if let Some(list) = lang.get_mut("voices").and_then(Value::as_array_mut) {
            list.sort_by(|a, b| {
                a.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .cmp(b.get("name").and_then(Value::as_str).unwrap_or(""))
            });
        }
    }
    json!({ "languages": languages, "byLang": Value::Object(by_lang) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_voices_group_by_language() {
        let raw = json!([
            { "ShortName": "vi-VN-HoaiMyNeural", "Locale": "vi-VN",
              "FriendlyName": "Microsoft HoaiMy Online (Natural) - Vietnamese (Vietnam)", "Gender": "Female" },
            { "ShortName": "en-US-AriaNeural", "Locale": "en-US",
              "FriendlyName": "Microsoft Aria Online (Natural) - English (United States)", "Gender": "Female" },
        ]);
        let grouped = group_by_lang(normalize_edge(raw), None);
        assert_eq!(grouped["byLang"]["vi"]["name"], json!("Vietnamese"));
        // `.replace(" Online (Natural) - ", " (")` on
        // "Microsoft HoaiMy Online (Natural) - Vietnamese (Vietnam)".
        assert_eq!(
            grouped["byLang"]["vi"]["voices"][0]["name"],
            json!("HoaiMy (Vietnamese (Vietnam)")
        );
        assert_eq!(grouped["languages"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn lang_filter_returns_only_voices() {
        let raw = json!([
            { "ShortName": "vi-VN-X", "Locale": "vi-VN", "FriendlyName": "X", "Gender": "Female" },
            { "ShortName": "en-US-Y", "Locale": "en-US", "FriendlyName": "Y", "Gender": "Male" },
        ]);
        let out = group_by_lang(normalize_edge(raw), Some("en"));
        assert_eq!(out["voices"].as_array().unwrap().len(), 1);
        assert!(out.get("languages").is_none());
    }

    #[test]
    fn minimax_groups_and_sorts_custom_last() {
        let data = json!({
            "system_voice": [
                { "voice_id": "en_female_1", "voice_name": "Alpha" },
                { "voice_id": "vi_male_1", "voice_name": "Beta" },
            ],
            "voice_cloning": [{ "voice_id": "custom-1", "voice_name": "Mine" }],
        });
        let out = normalize_minimax(&data);
        let languages = out["languages"].as_array().unwrap();
        assert_eq!(languages.last().unwrap()["code"], json!("Custom"));
        assert_eq!(out["byLang"]["en"]["voices"][0]["name"], json!("Alpha"));
        assert_eq!(
            out["byLang"]["Custom"]["voices"][0]["name"],
            json!("Mine · Cloned")
        );
    }
}
