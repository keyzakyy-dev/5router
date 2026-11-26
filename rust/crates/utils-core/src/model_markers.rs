//! Port of `open-sse/utils/modelMarkers.js`.
//!
//! Claude Code appends `[1m]` when the 1M-context beta is on. The marker never
//! matches a model id, so it is stripped before resolution; the capability
//! itself travels in the `anthropic-beta` header.

/// `stripModelContextMarker` result. `model` is `None` for a non-string input
/// (JS returns the value untouched, which for `null`/`undefined` is `null`).
#[derive(Debug, PartialEq, Eq)]
pub struct StrippedModel {
    pub model: Option<String>,
    pub context_marker: Option<String>,
}

pub fn strip_model_context_marker(model: Option<&str>) -> StrippedModel {
    let Some(raw) = model else {
        return StrippedModel {
            model: None,
            context_marker: None,
        };
    };
    let trimmed = raw.trim();
    // /\[1m\]$/i — ASCII case-insensitive, anchored at the end.
    if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case("[1m]") {
        let cut = trimmed.len() - 4;
        return StrippedModel {
            model: Some(trimmed[..cut].to_string()),
            context_marker: Some(trimmed[cut + 1..cut + 3].to_lowercase()),
        };
    }
    StrippedModel {
        model: Some(raw.to_string()),
        context_marker: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_anchored_marker() {
        assert_eq!(
            strip_model_context_marker(Some("claude-opus-5[1m]")),
            StrippedModel {
                model: Some("claude-opus-5".into()),
                context_marker: Some("1m".into())
            }
        );
        // trim first, then match; marker lowercased in the result.
        assert_eq!(
            strip_model_context_marker(Some(" x[1M] ")),
            StrippedModel {
                model: Some("x".into()),
                context_marker: Some("1m".into())
            }
        );
    }

    #[test]
    fn leaves_other_input_alone() {
        assert_eq!(
            strip_model_context_marker(Some("plain")),
            StrippedModel {
                model: Some("plain".into()),
                context_marker: None
            }
        );
        // Unanchored marker is not a match.
        assert_eq!(
            strip_model_context_marker(Some("a[1m]b")),
            StrippedModel {
                model: Some("a[1m]b".into()),
                context_marker: None
            }
        );
        assert_eq!(
            strip_model_context_marker(None),
            StrippedModel {
                model: None,
                context_marker: None
            }
        );
    }
}
