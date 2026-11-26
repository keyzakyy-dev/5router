//! Port of `open-sse/providers/visionPatterns.js`.
//!
//! Name-based vision detection — the last resort when neither the catalog file
//! nor the capability tables know a model. **Only ever turns vision ON**; nothing
//! here can turn a declared capability off.
//!
//! # Why the `regex` crate, and why case-SENSITIVE
//!
//! The three patterns use alternation, a character class and `[0-9]` quantifiers
//! that would be more code than they are worth by hand. But the `i` flag is
//! **not** portable: measured, Rust's `(?i)` folds `ſ` (U+017F) and `s` together
//! while JavaScript's non-`u` `RegExp` does not:
//!
//! ```text
//! ^s$ /i  vs "ſ"   JS false   Rust (?i) true
//! ^ſ$ /i  vs "s"   JS false   Rust (?i) true
//! ```
//!
//! So the source's own pipeline is reproduced instead: `String(x).toLowerCase()`
//! first, then a **case-sensitive** match against patterns written in lowercase.
//! Both languages lowercase identically for every character whose lowercase is
//! ASCII except U+212A (Kelvin sign), which lowercases to `k` in both — so the
//! approach agrees with the JS on every input, including the non-`u` quirks that
//! ADR-032 had to recreate by hand.
//!
//! # Non-string input
//!
//! `looksLikeVisionModel` accepts any value: `!modelId` makes `null`, `0`,
//! `""` and `false` return `false`, and anything else goes through
//! `String(modelId)` — so `{}` is `"[object object]"` and still `false`. The
//! Rust API takes `Option<&str>`, which covers every caller (`refine` passes
//! the model id from the request) but **cannot represent** the `{}`/number
//! cases. That is a deliberate limit, not an equivalence claim (ADR-034).

use std::sync::OnceLock;

use regex::Regex;

/// Separators that bound a modality word: `[-_/:.]`.
const SEP: &str = "[-_/:.]";

/// Image generation, video generation and non-chat models also carry these words
/// but take no image input — checked first so they can never match.
fn not_vision() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let pattern = [
            format!("(^|{SEP})(image|img)({SEP}|$)"),
            "stable-image".into(),
            "gen[0-9]_image".into(),
            "nanobanana".into(),
            "imagine".into(),
            "t2v".into(),
            "i2v".into(),
            "flux".into(),
            "dall".into(),
            "sdxl".into(),
            "diffusion".into(),
            "embed".into(),
            "rerank".into(),
            "guard".into(),
            "moderation".into(),
            "tts".into(),
            "stt".into(),
            "whisper".into(),
            "voice".into(),
            "speech".into(),
            "audio".into(),
        ]
        .join("|");
        Regex::new(&pattern).expect("NOT_VISION is a fixed, valid pattern")
    })
}

/// Explicit modality words, plus the `<digit>v` suffix vendors use for vision
/// variants (`glm-4.6v`, `glm-5v-turbo`). The digit-v branch requires a dotted
/// version so the never-shipped `gpt-4v` cannot match.
fn vision_name() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let pattern = [
            format!("(^|{SEP})(vision|vl|vlm|multimodal|omni|visual)({SEP}|$)"),
            format!(r"[0-9]\.[0-9]+v({SEP}|$)"),
            format!("(^|{SEP})glm-[0-9]+v({SEP}|$)"),
            "(^|[-_/:.])(llava|pixtral|internvl|cogvlm|minicpm-v|moondream|idefics|fuyu)"
                .to_string(),
        ]
        .join("|");
        Regex::new(&pattern).expect("VISION_NAME is a fixed, valid pattern")
    })
}

/// `looksLikeVisionModel(modelId)`.
///
/// * `None` and `Some("")` are the source's `!modelId` → `false`.
/// * Lowercase first (JS `String(x).toLowerCase()`), then match case-sensitively.
/// * The denylist wins: `"vision-embed"` is `false`.
pub fn looks_like_vision_model(model_id: Option<&str>) -> bool {
    let Some(model_id) = model_id else {
        return false;
    };
    if model_id.is_empty() {
        return false;
    }
    let id = model_id.to_lowercase();
    if not_vision().is_match(&id) {
        return false;
    }
    vision_name().is_match(&id)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every expectation measured against the live module.

    #[test]
    fn falsy_inputs_are_false() {
        assert!(!looks_like_vision_model(None));
        assert!(!looks_like_vision_model(Some("")));
    }

    #[test]
    fn name_signals() {
        for m in [
            "qwen3-vl-plus",
            "glm-4.6v",
            "glm-5v-turbo",
            "deepseek-v4-flash-vision-exp",
            "llava-1.6",
            "pixtral-12b",
            "minicpm-v-2.6",
            "idefics-2",
            "fuyu-8b",
        ] {
            assert!(looks_like_vision_model(Some(m)), "{m}");
        }
        for m in [
            "gpt-4v",
            "claude-opus-4.8",
            "gpt-4o",
            "text-embedding-3",
            "sdxl-turbo",
            "flux-pro",
        ] {
            assert!(!looks_like_vision_model(Some(m)), "{m}");
        }
    }

    #[test]
    fn separators_and_anchoring() {
        // A digit before the word is still a boundary, as is the string edge.
        for m in [
            "123-vision",
            "vision-",
            "-vision",
            "foo:vision",
            "foo.vision.bar",
        ] {
            assert!(looks_like_vision_model(Some(m)), "{m}");
        }
        // No separator on either side is not a word boundary.
        assert!(!looks_like_vision_model(Some("myvisionmodel")));
    }

    #[test]
    fn denylist_beats_allowlist() {
        for m in [
            "vision-embed",
            "foo-image-bar",
            "my-img-model",
            "x:img:y",
            "stable-image",
            "gen1_image",
            "nanobanana",
            "imagine-x",
            "text-embed-3",
            "bge-rerank",
            "llama-guard-3",
            "omni-moderation-latest",
            "whisper-1",
            "speech-x",
            "audio-x",
            "stt-x",
            "tts-x",
            "t2v-model",
            "sdxl-turbo",
        ] {
            assert!(!looks_like_vision_model(Some(m)), "{m}");
        }
    }

    #[test]
    fn case_insensitive_like_js() {
        assert!(looks_like_vision_model(Some("GLM-4.6V")));
        assert!(looks_like_vision_model(Some("Qwen3-VL-Plus")));
        assert!(!looks_like_vision_model(Some("IMAGE-GEN")));
    }

    #[test]
    fn long_s_is_not_s() {
        // JS `/s/i` does not match `ſ`; `(?i)` in Rust would. Lowercasing first
        // and matching case-sensitively keeps the JS answer.
        assert!(looks_like_vision_model(Some("ſ-vision")));
        assert!(!looks_like_vision_model(Some("ſ")));
        // U+017F is not in any pattern, but U+212A lowercases to `k` in both.
        assert!(looks_like_vision_model(Some("K-vision")));
    }
}
