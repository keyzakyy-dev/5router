//! Stop-reason vocabulary and disposition for the Kiro EventStream transformer.
//!
//! Port of the helpers at the bottom of `open-sse/executors/kiro.js`:
//! `normalizeStopReason`, `stopDisposition`, `mergeStopReason`,
//! `isEllipsisOnly`, `isShortFutureAction`.

/// Reasons folded into `length` when they arrive after the model streamed
/// content. `cancelled` / `pause_turn` are deliberately absent: abandoned turns
/// keep their partial content private.
pub const KIRO_TRUNCATION_STOP_REASONS: [&str; 2] = ["model_context_window_exceeded", "max_tokens"];

/// `isEllipsisOnly(value)` — the trimmed text is exactly `...` or `…`.
pub fn is_ellipsis_only(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed == "..." || trimmed == "…"
}

/// `normalizeStopReason(value)`.
///
/// `String(value || "")`: any falsy input (undefined, null, "", 0) becomes "".
/// Note the JS regexes are ASCII-only (`[a-z]`, `\s`), which matters for the
/// camel-case split and for `trim` — this uses the same character classes.
pub fn normalize_stop_reason(value: Option<&serde_json::Value>) -> Option<String> {
    use serde_json::Value;
    let raw = match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => js_number_core::js_number_to_string(n),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_number_core::js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    };
    if raw.is_empty() {
        return None;
    }

    let trimmed = trim_js_whitespace(&raw);
    let snake = camel_to_snake(&trimmed.to_ascii_lowercase());
    let normalized = collapse_separators(&snake);

    let mapped = match normalized.as_str() {
        "endturn" | "end_turn" | "stop" | "stop_sequence" => "end_turn",
        "tooluse" | "tool_use" | "tool_calls" => "tool_use",
        "maxtokens" | "max_tokens" | "max_output_tokens" | "length" => "max_tokens",
        other => other,
    };
    Some(mapped.to_string())
}

/// `String.prototype.trim` on ECMAScript whitespace plus line terminators.
fn trim_js_whitespace(value: &str) -> String {
    value
        .trim_matches(|c: char| {
            matches!(
                c,
                ' ' | '\t'
                    | '\n'
                    | '\r'
                    | '\u{000B}'
                    | '\u{000C}'
                    | '\u{00A0}'
                    | '\u{1680}'
                    | '\u{2000}'
                    ..='\u{200A}'
                        | '\u{2028}'
                        | '\u{2029}'
                        | '\u{202F}'
                        | '\u{205F}'
                        | '\u{3000}'
                        | '\u{FEFF}'
            )
        })
        .to_string()
}

/// `replace(/([a-z])([A-Z])/g, "$1_$2")` before lowercasing.
///
/// The source lowercases first, so the split never fires in practice; the
/// function is kept in that order to stay faithful and obvious.
fn camel_to_snake(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    for (index, c) in chars.iter().enumerate() {
        if index > 0 {
            let prev = chars[index - 1];
            if prev.is_ascii_lowercase() && c.is_ascii_uppercase() {
                out.push('_');
            }
        }
        out.push(*c);
    }
    out
}

/// `replace(/[\s-]+/g, "_")` with ASCII `\s` (space, tab, LF, CR, FF, VT).
fn collapse_separators(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut in_run = false;
    for c in value.chars() {
        let is_separator = matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{000B}' | '\u{000C}' | '-');
        if is_separator {
            if !in_run {
                out.push('_');
                in_run = true;
            }
        } else {
            out.push(c);
            in_run = false;
        }
    }
    out
}

/// `stopDisposition(stopReason, hasToolCalls)`.
pub fn stop_disposition(stop_reason: Option<&str>, has_tool_calls: bool) -> &'static str {
    static REFUSAL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let refusal = REFUSAL.get_or_init(|| {
        regex::Regex::new("(?:content.*filter|guardrail|safety|policy|blocked)")
            .expect("static regex")
    });

    let reason = stop_reason.unwrap_or("");
    if reason == "malformed_model_output" || reason == "invalid_model_output" {
        return "retryable_protocol_failure";
    }
    if reason == "cancelled" || reason == "pause_turn" || reason == "model_context_window_exceeded"
    {
        return "terminal_incomplete";
    }
    if reason == "refusal" || refusal.is_match(reason) {
        return "terminal_refusal";
    }
    if reason == "max_tokens" {
        return if has_tool_calls {
            "terminal_incomplete"
        } else {
            "length"
        };
    }
    if !reason.is_empty() && reason != "end_turn" && reason != "tool_use" {
        return "unknown_failure";
    }
    if has_tool_calls || reason == "tool_use" {
        return "tool_use";
    }
    if reason.is_empty() || reason == "end_turn" {
        return "complete";
    }
    "unknown_failure"
}

/// `mergeStopReason(current, incoming)` — the more severe reason wins.
pub fn merge_stop_reason(current: Option<&str>, incoming: Option<&str>) -> Option<String> {
    let Some(incoming) = incoming.filter(|r| !r.is_empty()) else {
        return current.map(str::to_string);
    };
    let Some(current) = current.filter(|r| !r.is_empty()) else {
        return Some(incoming.to_string());
    };

    fn severity(reason: &str) -> i32 {
        match stop_disposition(Some(reason), false) {
            "terminal_refusal" => 6,
            "terminal_incomplete" => 5,
            "unknown_failure" => 4,
            "retryable_protocol_failure" => 3,
            "length" => 2,
            _ => 1,
        }
    }

    if severity(incoming) > severity(current) {
        Some(incoming.to_string())
    } else {
        Some(current.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ellipsis_only_matches_both_spellings() {
        assert!(is_ellipsis_only("..."));
        assert!(is_ellipsis_only("  …  "));
        assert!(!is_ellipsis_only("...."));
        assert!(!is_ellipsis_only(""));
    }

    #[test]
    fn normalize_folds_the_documented_aliases() {
        assert_eq!(
            normalize_stop_reason(Some(&json!("endTurn"))).as_deref(),
            Some("end_turn")
        );
        assert_eq!(
            normalize_stop_reason(Some(&json!("TOOL_USE"))).as_deref(),
            Some("tool_use")
        );
        assert_eq!(
            normalize_stop_reason(Some(&json!("tool-calls"))).as_deref(),
            Some("tool_use")
        );
        assert_eq!(
            normalize_stop_reason(Some(&json!("max_output_tokens"))).as_deref(),
            Some("max_tokens")
        );
        assert_eq!(
            normalize_stop_reason(Some(&json!("stop sequence"))).as_deref(),
            Some("end_turn")
        );
    }

    #[test]
    fn normalize_keeps_unknown_reasons_and_folds_falsy_to_none() {
        assert_eq!(
            normalize_stop_reason(Some(&json!("model_context_window_exceeded"))).as_deref(),
            Some("model_context_window_exceeded")
        );
        assert_eq!(normalize_stop_reason(Some(&json!(""))), None);
        assert_eq!(normalize_stop_reason(None), None);
        assert_eq!(normalize_stop_reason(Some(&json!(null))), None);
    }

    #[test]
    fn disposition_follows_the_sources_cascade() {
        assert_eq!(
            stop_disposition(Some("malformed_model_output"), false),
            "retryable_protocol_failure"
        );
        assert_eq!(
            stop_disposition(Some("cancelled"), true),
            "terminal_incomplete"
        );
        assert_eq!(
            stop_disposition(Some("content_filter"), false),
            "terminal_refusal"
        );
        assert_eq!(stop_disposition(Some("refusal"), false), "terminal_refusal");
        assert_eq!(stop_disposition(Some("max_tokens"), false), "length");
        // max_tokens with calls is incomplete, not length.
        assert_eq!(
            stop_disposition(Some("max_tokens"), true),
            "terminal_incomplete"
        );
        assert_eq!(
            stop_disposition(Some("weird_reason"), false),
            "unknown_failure"
        );
        assert_eq!(stop_disposition(Some("tool_use"), false), "tool_use");
        assert_eq!(stop_disposition(Some("end_turn"), false), "complete");
        assert_eq!(stop_disposition(None, false), "complete");
        assert_eq!(stop_disposition(None, true), "tool_use");
    }

    #[test]
    fn merge_keeps_the_more_severe_reason() {
        assert_eq!(
            merge_stop_reason(None, Some("end_turn")).as_deref(),
            Some("end_turn")
        );
        assert_eq!(
            merge_stop_reason(Some("end_turn"), None).as_deref(),
            Some("end_turn")
        );
        // refusal (6) beats end_turn (1).
        assert_eq!(
            merge_stop_reason(Some("end_turn"), Some("refusal")).as_deref(),
            Some("refusal")
        );
        // and is not downgraded by a later, milder reason.
        assert_eq!(
            merge_stop_reason(Some("refusal"), Some("end_turn")).as_deref(),
            Some("refusal")
        );
        // equal severity keeps the current one.
        assert_eq!(
            merge_stop_reason(Some("end_turn"), Some("tool_use")).as_deref(),
            Some("end_turn")
        );
    }
}
