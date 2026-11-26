//! Port of `open-sse/config/ttsModels.js` and `open-sse/config/googleTtsLanguages.js`.
//!
//! The tables are generated from the live JS modules by
//! `tests/compat/gen-config-core-tables.mjs` (see `tables_generated.rs`), so a
//! drift in either side fails the crosscheck instead of being hand-copied
//! incorrectly. Field order inside a `Voice` is preserved because the object is
//! serialised straight to the client.

pub use crate::tables_generated::{
    BUILD_TTS_PROVIDER_MODEL_KEYS, GOOGLE_TTS_LANGUAGES, TTS_PROVIDERS,
};

/// One voice/language entry, fields in the JS literal's insertion order.
pub struct Voice {
    pub fields: &'static [(&'static str, &'static str)],
}

impl Voice {
    pub fn get(&self, key: &str) -> Option<&'static str> {
        self.fields.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    pub fn to_json(&self) -> serde_json::Value {
        // serde_json with `preserve_order` keeps insertion order.
        let mut map = serde_json::Map::new();
        for (k, v) in self.fields {
            map.insert(
                (*k).to_string(),
                serde_json::Value::String((*v).to_string()),
            );
        }
        serde_json::Value::Object(map)
    }
}

pub struct TtsProvider {
    pub name: &'static str,
    pub models: &'static [Voice],
    pub defaults: &'static [Voice],
    /// `(modelId, voices)` pairs, in the JS object's key order.
    pub voices: &'static [(&'static str, &'static [Voice])],
    pub all_voices: &'static [Voice],
}

pub fn tts_provider(name: &str) -> Option<&'static TtsProvider> {
    TTS_PROVIDERS.iter().find(|p| p.name == name)
}

/// `getTtsVoicesForModel(provider, modelId)`: `None` when the provider has no
/// `voices` map at all; otherwise the model's list, else `allVoices`, else `None`.
pub fn get_tts_voices_for_model(provider: &str, model_id: &str) -> Option<&'static [Voice]> {
    let cfg = tts_provider(provider)?;
    if cfg.voices.is_empty() {
        return None;
    }
    if let Some((_, list)) = cfg.voices.iter().find(|(m, _)| *m == model_id) {
        return Some(list);
    }
    if cfg.all_voices.is_empty() {
        None
    } else {
        Some(cfg.all_voices)
    }
}

/// `buildTtsProviderModels()` rebuilt from the same tables, keyed and ordered
/// exactly as the JS object literal builds them.
pub fn build_tts_provider_models() -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    let list = |voices: &'static [Voice]| {
        serde_json::Value::Array(voices.iter().map(Voice::to_json).collect())
    };
    for p in TTS_PROVIDERS.iter() {
        if !p.models.is_empty() {
            out.insert(format!("{}-tts-models", p.name), list(p.models));
        }
        if !p.all_voices.is_empty() {
            out.insert(format!("{}-tts-voices", p.name), list(p.all_voices));
        }
        if !p.defaults.is_empty() {
            out.insert(p.name.to_string(), list(p.defaults));
        }
    }
    // The JS module re-assigns these two after the loop for backward compat;
    // the keys already exist from the loop above, so only the value is reaffirmed.
    for name in ["openai", "openrouter"] {
        let p = tts_provider(name).expect("openai/openrouter exist in the table");
        out.insert(format!("{name}-tts-voices"), list(p.all_voices));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_count_and_order() {
        let names: Vec<&str> = TTS_PROVIDERS.iter().map(|p| p.name).collect();
        assert_eq!(
            names,
            vec![
                "openai",
                "openrouter",
                "elevenlabs",
                "edge-tts",
                "local-device",
                "google-tts",
                "gemini",
                "xiaomi-mimo",
                "ollama-local"
            ]
        );
        assert_eq!(GOOGLE_TTS_LANGUAGES.len(), 60);
    }

    #[test]
    fn voice_field_order_is_insertion_order() {
        // xiaomi-mimo entries are built as `{ type: "tts", ...v }` → type first.
        let voices = get_tts_voices_for_model("xiaomi-mimo", "mimo-v2.5-tts").unwrap();
        assert_eq!(voices[0].fields[0].0, "type");
        // openai entries go through `v()` → `{ ...VOICES[k], type: "tts" }` → type last.
        let openai = get_tts_voices_for_model("openai", "tts-1").unwrap();
        assert_eq!(openai[0].fields[0].0, "id");
        assert_eq!(openai[0].fields.last().unwrap().0, "type");
        assert_eq!(openai.len(), 9);
    }

    #[test]
    fn fallback_and_missing_cases() {
        assert!(get_tts_voices_for_model("elevenlabs", "eleven_v4").is_none());
        assert!(get_tts_voices_for_model("nope", "x").is_none());
        let gemini = get_tts_voices_for_model("gemini", "unknown-model").unwrap();
        assert_eq!(gemini.len(), 30); // allVoices fallback
    }

    #[test]
    fn build_tts_keys_match_generated_list() {
        let built = build_tts_provider_models();
        let keys: Vec<&str> = built.keys().map(|s| s.as_str()).collect();
        assert_eq!(keys, BUILD_TTS_PROVIDER_MODEL_KEYS.to_vec());
        assert_eq!(keys.len(), 13);
    }
}
