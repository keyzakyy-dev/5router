//! Port of `open-sse/config/embeddingParams.js`.

pub const INPUT_TYPE_PARAM: &str = "input_type";
pub const INPUT_TYPE_VALUES: [&str; 2] = ["query", "passage"];
pub const DEFAULT_INPUT_TYPE: &str = "query";

/// `resolveInputType`: `None` when the model declares no `input_type` param.
/// A client value that is not one of the two accepted strings (after JS
/// `trim().toLowerCase()`) falls back to the default.
pub fn resolve_input_type(
    declared_params: Option<&[String]>,
    client_value: Option<&str>,
) -> Option<&'static str> {
    let declared = declared_params?;
    if !declared.iter().any(|p| p == INPUT_TYPE_PARAM) {
        return None;
    }
    let raw = client_value
        .map(|v| v.trim().to_lowercase())
        .unwrap_or_default();
    Some(if raw == "passage" {
        "passage"
    } else {
        DEFAULT_INPUT_TYPE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn no_declared_param_means_no_value() {
        assert_eq!(resolve_input_type(None, Some("query")), None);
        assert_eq!(
            resolve_input_type(Some(&params(&["dimensions"])), Some("query")),
            None
        );
    }

    #[test]
    fn declared_param_resolves_with_default() {
        let p = params(&["input_type"]);
        assert_eq!(resolve_input_type(Some(&p), None), Some("query"));
        assert_eq!(resolve_input_type(Some(&p), Some("   ")), Some("query"));
        assert_eq!(resolve_input_type(Some(&p), Some("bogus")), Some("query"));
    }

    #[test]
    fn passage_is_case_and_space_insensitive() {
        let p = params(&["input_type"]);
        assert_eq!(
            resolve_input_type(Some(&p), Some(" PASSAGE ")),
            Some("passage")
        );
        assert_eq!(resolve_input_type(Some(&p), Some("Query")), Some("query"));
    }
}
