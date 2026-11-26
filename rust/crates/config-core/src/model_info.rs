//! Port of `open-sse/config/models.js`.
//!
//! `MODEL_INFO` is an empty object in the source, so `getModelInfo` always
//! returns the default. The override table stays a parameter so a future entry
//! does not need a signature change; its shape mirrors the JS spread.

pub struct ModelInfo {
    pub types: Vec<String>,
    pub context_window: i64,
}

pub const DEFAULT_MODEL_TYPES: [&str; 1] = ["chat"];
pub const DEFAULT_CONTEXT_WINDOW: i64 = 200000;

pub fn default_model_info() -> ModelInfo {
    ModelInfo {
        types: DEFAULT_MODEL_TYPES.iter().map(|s| s.to_string()).collect(),
        context_window: DEFAULT_CONTEXT_WINDOW,
    }
}

/// `getModelInfo(modelId)`: the default overlaid by any registered override.
/// `MODEL_INFO` is empty today, so `overrides` is always `None` at call sites.
pub fn get_model_info(overrides: Option<&ModelInfo>) -> ModelInfo {
    match overrides {
        None => default_model_info(),
        Some(o) => ModelInfo {
            types: o.types.clone(),
            context_window: o.context_window,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_the_only_answer_today() {
        let info = get_model_info(None);
        assert_eq!(info.types, vec!["chat".to_string()]);
        assert_eq!(info.context_window, 200000);
        assert_eq!(DEFAULT_MODEL_TYPES, ["chat"]);
    }
}
