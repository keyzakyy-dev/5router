use serde_json::Value;

use crate::capabilities_generated::{
    MODEL_CAPABILITIES, PATTERN_CAPABILITIES, PROVIDER_CAPABILITIES,
};

#[derive(Debug, Clone, PartialEq)]
pub enum CapValue {
    Bool(bool),
    Num(i64),
    Str(&'static str),
    Null,
    Range(i64, i64),
}

pub type Fields = &'static [(&'static str, CapValue)];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCapabilities {
    pub vision: bool,
    pub pdf: bool,
    pub audio_input: bool,
    pub video_input: bool,
    pub image_output: bool,
    pub audio_output: bool,
    pub search: bool,
    pub tools: bool,
    pub reasoning: bool,
    pub thinking_format: Option<String>,
    pub thinking_can_disable: bool,
    pub thinking_range: Option<(i64, i64)>,
    pub thinking_effort_supported: bool,
    pub context_window: i64,
    pub max_output: i64,
    pub thinking_off_type: Option<String>,
    pub forced_tool_choice: Option<bool>,
    pub long_decode: Option<bool>,
}

impl Default for ModelCapabilities {
    fn default() -> Self {
        ModelCapabilities {
            vision: false,
            pdf: false,
            audio_input: false,
            video_input: false,
            image_output: false,
            audio_output: false,
            search: false,
            tools: true,
            reasoning: false,
            thinking_format: None,
            thinking_can_disable: true,
            thinking_range: None,
            thinking_effort_supported: false,
            context_window: 200_000,
            max_output: 64_000,
            thinking_off_type: None,
            forced_tool_choice: None,
            long_decode: None,
        }
    }
}

impl ModelCapabilities {
    pub fn from_fields(fields: Fields) -> Self {
        let mut caps = Self::default();
        caps.apply(fields);
        caps
    }

    pub fn apply(&mut self, fields: Fields) {
        for (key, val) in fields {
            match (*key, val) {
                ("vision", CapValue::Bool(b)) => self.vision = *b,
                ("pdf", CapValue::Bool(b)) => self.pdf = *b,
                ("audioInput", CapValue::Bool(b)) => self.audio_input = *b,
                ("videoInput", CapValue::Bool(b)) => self.video_input = *b,
                ("imageOutput", CapValue::Bool(b)) => self.image_output = *b,
                ("audioOutput", CapValue::Bool(b)) => self.audio_output = *b,
                ("search", CapValue::Bool(b)) => self.search = *b,
                ("tools", CapValue::Bool(b)) => self.tools = *b,
                ("reasoning", CapValue::Bool(b)) => self.reasoning = *b,
                ("thinkingFormat", CapValue::Str(s)) => {
                    self.thinking_format = Some((*s).to_string())
                }
                ("thinkingFormat", CapValue::Null) => self.thinking_format = None,
                ("thinkingCanDisable", CapValue::Bool(b)) => self.thinking_can_disable = *b,
                ("thinkingRange", CapValue::Range(min, max)) => {
                    self.thinking_range = Some((*min, *max))
                }
                ("thinkingRange", CapValue::Null) => self.thinking_range = None,
                ("thinkingEffortSupported", CapValue::Bool(b)) => {
                    self.thinking_effort_supported = *b
                }
                ("contextWindow", CapValue::Num(n)) => self.context_window = *n,
                ("maxOutput", CapValue::Num(n)) => self.max_output = *n,
                ("thinkingOffType", CapValue::Str(s)) => {
                    self.thinking_off_type = Some((*s).to_string())
                }
                ("forcedToolChoice", CapValue::Bool(b)) => self.forced_tool_choice = Some(*b),
                ("longDecode", CapValue::Bool(b)) => self.long_decode = Some(*b),
                _ => {}
            }
        }
    }

    pub fn to_json(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("vision".into(), Value::Bool(self.vision));
        map.insert("pdf".into(), Value::Bool(self.pdf));
        map.insert("audioInput".into(), Value::Bool(self.audio_input));
        map.insert("videoInput".into(), Value::Bool(self.video_input));
        map.insert("imageOutput".into(), Value::Bool(self.image_output));
        map.insert("audioOutput".into(), Value::Bool(self.audio_output));
        map.insert("search".into(), Value::Bool(self.search));
        map.insert("tools".into(), Value::Bool(self.tools));
        map.insert("reasoning".into(), Value::Bool(self.reasoning));
        map.insert(
            "thinkingFormat".into(),
            self.thinking_format
                .as_ref()
                .map(|s| Value::String(s.clone()))
                .unwrap_or(Value::Null),
        );
        map.insert(
            "thinkingCanDisable".into(),
            Value::Bool(self.thinking_can_disable),
        );
        map.insert(
            "thinkingRange".into(),
            self.thinking_range
                .map(|(min, max)| serde_json::json!({ "min": min, "max": max }))
                .unwrap_or(Value::Null),
        );
        map.insert(
            "thinkingEffortSupported".into(),
            Value::Bool(self.thinking_effort_supported),
        );
        map.insert(
            "contextWindow".into(),
            serde_json::json!(self.context_window),
        );
        map.insert("maxOutput".into(), serde_json::json!(self.max_output));
        if let Some(ref tot) = self.thinking_off_type {
            map.insert("thinkingOffType".into(), Value::String(tot.clone()));
        }
        if let Some(ftc) = self.forced_tool_choice {
            map.insert("forcedToolChoice".into(), Value::Bool(ftc));
        }
        if let Some(ld) = self.long_decode {
            map.insert("longDecode".into(), Value::Bool(ld));
        }
        Value::Object(map)
    }
}

pub fn base_model(model: &str) -> &str {
    match model.rfind('/') {
        Some(i) => &model[i + 1..],
        None => model,
    }
}

pub fn model_row(model: &str) -> Option<Fields> {
    MODEL_CAPABILITIES
        .iter()
        .find(|(name, _)| *name == model)
        .map(|(_, fields)| *fields)
}

pub fn provider_model_row(provider: &str, model: &str) -> Option<Fields> {
    PROVIDER_CAPABILITIES
        .iter()
        .find(|(p, m, _)| *p == provider && *m == model)
        .map(|(_, _, fields)| *fields)
}

pub fn pattern_for_model(model: &str, base: &str) -> Option<Fields> {
    PATTERN_CAPABILITIES
        .iter()
        .find(|(pattern, _)| match_pattern(pattern, base) || match_pattern(pattern, model))
        .map(|(_, fields)| *fields)
}

fn refine(base: Option<Fields>, _provider: Option<&str>, model: &str) -> ModelCapabilities {
    let mut caps = ModelCapabilities::default();
    if let Some(fields) = base {
        caps.apply(fields);
    }
    if !caps.vision && looks_like_vision_model(model) {
        caps.vision = true;
    }
    caps
}

const COMMANDCODE_TEXT_ONLY: [&str; 23] = [
    "deepseek/deepseek-v4-pro",
    "deepseek/deepseek-v4-flash",
    "deepseek/deepseek-v4-flash-fast",
    "zai-org/glm-5.3",
    "zai-org/glm-5.2",
    "zai-org/glm-5.2-fast",
    "zai-org/glm-5.1",
    "zai-org/glm-5",
    "minimaxai/minimax-m2.7",
    "minimax/minimax-m2.7-free",
    "minimaxai/minimax-m2.5",
    "xiaomi/mimo-v2.5-pro",
    "qwen/qwen3.6-max-preview",
    "qwen/qwen3.7-max",
    "meituan/longcat-2.0:free",
    "stepfun/step-3.5-flash",
    "tencent/hy4-preview",
    "tencent/hy3",
    "tencent/hy3-paid",
    "nvidia/nemotron-3-ultra-550b-a55b",
    "poolside/laguna-s-2.1-free",
    "inclusionai/ling-3.0-flash-free",
    "inclusionai/ling-3.0-flash-sante:free",
];

pub fn is_commandcode_text_only(model: &str) -> bool {
    let key = model.to_ascii_lowercase();
    if COMMANDCODE_TEXT_ONLY.contains(&key.as_str()) {
        return true;
    }
    for &id in &COMMANDCODE_TEXT_ONLY {
        let base = id.rfind('/').map(|i| &id[i + 1..]).unwrap_or(id);
        if key == base || key.ends_with(&format!("/{base}")) {
            return true;
        }
    }
    false
}

fn commandcode_fallback(model: &str) -> ModelCapabilities {
    ModelCapabilities {
        reasoning: true,
        thinking_format: Some("commandcode".to_string()),
        thinking_effort_supported: true,
        vision: !is_commandcode_text_only(model),
        context_window: 1_000_000,
        max_output: 384_000,
        ..ModelCapabilities::default()
    }
}

pub fn get_capabilities_for_model(provider: Option<&str>, model: &str) -> ModelCapabilities {
    if model.is_empty() {
        return ModelCapabilities::default();
    }
    let base = base_model(model);

    if matches!(provider, Some("commandcode") | Some("cmc")) {
        if let Some(caps) = provider_model_row("commandcode", model) {
            return ModelCapabilities::from_fields(caps);
        }
        if let Some(caps) = provider_model_row("commandcode", base) {
            return ModelCapabilities::from_fields(caps);
        }
        return commandcode_fallback(model);
    }

    // 1. Provider-specific override
    if let Some(p) = provider.filter(|p| !p.is_empty()) {
        if let Some(caps) = provider_model_row(p, model) {
            return ModelCapabilities::from_fields(caps);
        }
        if let Some(caps) = provider_model_row(p, base) {
            return ModelCapabilities::from_fields(caps);
        }
    }

    // 2. Canonical exact
    if let Some(caps) = model_row(base) {
        return refine(Some(caps), provider, model);
    }
    if let Some(caps) = model_row(model) {
        return refine(Some(caps), provider, model);
    }

    // 3. Pattern match
    if let Some(caps) = pattern_for_model(model, base) {
        return refine(Some(caps), provider, model);
    }

    // 4. Floor
    refine(None, provider, model)
}

pub fn looks_like_vision_model(model_id: &str) -> bool {
    if model_id.is_empty() {
        return false;
    }
    let id = model_id.to_ascii_lowercase();
    static NOT_VISION: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static VISION_NAME: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();

    let not_vision = NOT_VISION.get_or_init(|| {
        let sep = "[-_/:.]";
        let pattern = format!(
            r"(?i)(?:^|{sep})(?:image|img)(?:{sep}|$)|stable-image|gen[0-9]_image|nanobanana|imagine|t2v|i2v|flux|dall|sdxl|diffusion|embed|rerank|guard|moderation|tts|stt|whisper|voice|speech|audio",
            sep = sep
        );
        regex::Regex::new(&pattern).unwrap()
    });

    let vision_name = VISION_NAME.get_or_init(|| {
        let sep = "[-_/:.]";
        let pattern = format!(
            r"(?i)(?:^|{sep})(?:vision|vl|vlm|multimodal|omni|visual)(?:{sep}|$)|[0-9]\.[0-9]+v(?:{sep}|$)|(?:^|{sep})glm-[0-9]+v(?:{sep}|$)|(?:^|[-_/:.])(?:llava|pixtral|internvl|cogvlm|minicpm-v|moondream|idefics|fuyu)",
            sep = sep
        );
        regex::Regex::new(&pattern).unwrap()
    });

    if not_vision.is_match(&id) {
        return false;
    }
    vision_name.is_match(&id)
}

pub fn is_gemini4_model(model: &str) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"(?i)(?:^|/)gemini-4(?:$|[-.])").unwrap());
    re.is_match(model)
}

pub fn match_pattern(pattern: &str, model: &str) -> bool {
    let pat = pattern.to_ascii_lowercase();
    let text = model.to_ascii_lowercase();
    glob_match(
        &pat.chars().collect::<Vec<_>>(),
        &text.chars().collect::<Vec<_>>(),
    )
}

fn glob_match(pat: &[char], text: &[char]) -> bool {
    let mut p = 0;
    let mut t = 0;
    let mut star_p = None;
    let mut star_t = 0;
    while t < text.len() {
        if p < pat.len() && (pat[p] == text[t] || pat[p] == '?') {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star_p = Some(p);
            p += 1;
            star_t = t;
        } else if let Some(sp) = star_p {
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}
