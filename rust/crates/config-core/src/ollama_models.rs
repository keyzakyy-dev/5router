//! Port of `open-sse/config/ollamaModels.js`.
//!
//! Fixed stub payload served by the `/api/tags` mock — not real installed
//! models. Field order inside each entry matches the JS object literal, since
//! the body is serialised straight to the client.

pub struct OllamaModelDetails {
    pub format: &'static str,
    pub family: &'static str,
    pub parameter_size: &'static str,
    pub quantization_level: &'static str,
}

pub struct OllamaModel {
    pub name: &'static str,
    pub modified_at: &'static str,
    pub size: i64,
    pub digest: &'static str,
    pub details: OllamaModelDetails,
}

pub const OLLAMA_MODELS: [OllamaModel; 2] = [
    OllamaModel {
        name: "llama3.2",
        modified_at: "2025-12-26T00:00:00Z",
        size: 2_000_000_000,
        digest: "abc123def456",
        details: OllamaModelDetails {
            format: "gguf",
            family: "llama",
            parameter_size: "3B",
            quantization_level: "Q4_K_M",
        },
    },
    OllamaModel {
        name: "qwen2.5",
        modified_at: "2025-12-26T00:00:00Z",
        size: 4_000_000_000,
        digest: "def456abc123",
        details: OllamaModelDetails {
            format: "gguf",
            family: "qwen",
            parameter_size: "7B",
            quantization_level: "Q4_K_M",
        },
    },
];

/// The body of `GET /api/tags` as the literal JSON the JS module produces —
/// keys in insertion order, numbers unquoted.
pub fn ollama_tags_json() -> serde_json::Value {
    let models: Vec<serde_json::Value> = OLLAMA_MODELS
        .iter()
        .map(|m| {
            serde_json::json!({
                "name": m.name,
                "modified_at": m.modified_at,
                "size": m.size,
                "digest": m.digest,
                "details": {
                    "format": m.details.format,
                    "family": m.details.family,
                    "parameter_size": m.details.parameter_size,
                    "quantization_level": m.details.quantization_level,
                },
            })
        })
        .collect();
    serde_json::json!({ "models": models })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_models_with_exact_sizes() {
        assert_eq!(OLLAMA_MODELS.len(), 2);
        assert_eq!(OLLAMA_MODELS[0].name, "llama3.2");
        assert_eq!(OLLAMA_MODELS[0].size, 2_000_000_000);
        assert_eq!(OLLAMA_MODELS[1].details.family, "qwen");
    }

    #[test]
    fn tags_json_keeps_key_order() {
        let text = serde_json::to_string(&ollama_tags_json()).unwrap();
        assert!(text.starts_with("{\"models\":[{\"name\":\"llama3.2\",\"modified_at\":"));
        assert!(text.contains("\"size\":2000000000,"));
        assert!(text.contains("\"parameter_size\":\"3B\""));
    }
}
