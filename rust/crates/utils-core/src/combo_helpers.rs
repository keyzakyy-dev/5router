//! Port of the pure helpers shared by `open-sse/services/combo.js` and
//! `open-sse/services/compact.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `getComboModelsFromData(modelStr, combosData)` | [`get_combo_models_from_data`] |
//! | `isZeroContentResponse(data)` | [`is_zero_content_response`] |
//!
//! Both modules export the first function with an identical body; `combo.js` is
//! the canonical copy (the one `src/sse/handlers/fetch.js` imports), so the port
//! follows it.
//!
//! **Not ported:** `handleComboChat` and every other export of `combo.js` — they
//! drive responses, retries and a smart router.

use serde_json::Value;

/// `getComboModelsFromData(modelStr, combosData)`.
///
/// `None` means "not a combo" — the source's `null`. Three rules decide it:
/// a `/` in the model string short-circuits, `combosData` may be an array or an
/// object with a `combos` array, and a combo with an **empty** `models` array is
/// not a combo.
pub fn get_combo_models_from_data(
    model_str: &str,
    combos_data: Option<&Value>,
) -> Option<Vec<Value>> {
    // `modelStr.includes("/")` — a provider/model pair is never a combo name.
    if model_str.contains('/') {
        return None;
    }
    let combos: Vec<Value> = match combos_data {
        Some(Value::Array(items)) => items.clone(),
        // `combosData?.combos || []`
        Some(other) => other
            .get("combos")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        None => Vec::new(),
    };

    let combo = combos
        .iter()
        .find(|combo| combo.get("name").and_then(Value::as_str) == Some(model_str))?;
    // `combo.models && combo.models.length > 0`
    let models = combo.get("models").and_then(Value::as_array)?;
    if models.is_empty() {
        return None;
    }
    // The source returns the caller's array **by reference**, with whatever
    // members it holds — a non-string survives (`["m", 5, "n"]` is returned
    // verbatim). Filtering here would change the observable result, so the
    // values are cloned as-is.
    Some(models.clone())
}

/// `isZeroContentResponse(data)` — a 2xx body carrying no usable content, so a
/// combo can fall through to the next model.
///
/// Two shapes are inspected, and **both may run**: an OpenAI `choices` array
/// and an Anthropic `content` array can coexist in one body, and the source
/// tests them sequentially without returning early.
pub fn is_zero_content_response(data: &Value) -> bool {
    if !data.is_object() {
        return false;
    }

    // OpenAI chat format.
    if let Some(choices) = data.get("choices").and_then(Value::as_array) {
        if choices.is_empty() {
            return true;
        }
        let choice = &choices[0];
        if choice.is_null() {
            return true;
        }
        // `choice.message || choice.delta`
        let msg = choice
            .get("message")
            .filter(|value| js_truthy(value))
            .or_else(|| choice.get("delta").filter(|value| js_truthy(value)));

        let content = msg.and_then(|m| m.get("content"));
        let has_content = match content {
            Some(Value::String(text)) => !text.trim().is_empty(),
            Some(Value::Array(items)) => !items.is_empty(),
            _ => false,
        };
        let has_tool_calls = msg
            .and_then(|m| m.get("tool_calls"))
            .and_then(Value::as_array)
            .is_some_and(|calls| !calls.is_empty())
            || msg
                .and_then(|m| m.get("function_call"))
                .is_some_and(js_truthy);
        let has_reasoning = msg
            .and_then(|m| m.get("reasoning_content"))
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty());

        let finish = choice.get("finish_reason").and_then(Value::as_str);
        let is_normal_finish = matches!(
            finish,
            Some("stop") | Some("length") | Some("tool_calls") | Some("function_call")
        );

        if !has_content
            && !has_tool_calls
            && !has_reasoning
            && (!is_normal_finish || finish == Some("in_progress") || finish == Some("incomplete"))
        {
            return true;
        }
    }

    // Anthropic messages format.
    if let Some(content) = data.get("content").and_then(Value::as_array) {
        let has_content = content.iter().any(|block| {
            let is_text = block.get("type").and_then(Value::as_str) == Some("text")
                && block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.trim().is_empty());
            let is_tool_use = block.get("type").and_then(Value::as_str) == Some("tool_use");
            is_text || is_tool_use
        });
        let stop_reason = data
            .get("stop_reason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if !has_content && stop_reason.is_none() {
            return true;
        }
        if !has_content && matches!(stop_reason, Some("in_progress") | Some("incomplete")) {
            return true;
        }
    }

    false
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_slash_makes_the_name_a_provider_pair_not_a_combo() {
        let combos = json!([{"name": "a/b", "models": ["m"]}]);
        assert!(get_combo_models_from_data("a/b", Some(&combos)).is_none());
    }

    #[test]
    fn both_the_array_and_the_object_shape_resolve() {
        let as_array = json!([{"name": "c", "models": ["m1", "m2"]}]);
        assert_eq!(
            get_combo_models_from_data("c", Some(&as_array)),
            Some(vec![json!("m1"), json!("m2")])
        );
        let as_object = json!({"combos": [{"name": "c", "models": ["m3"]}]});
        assert_eq!(
            get_combo_models_from_data("c", Some(&as_object)),
            Some(vec![json!("m3")])
        );
    }

    #[test]
    fn the_array_is_returned_verbatim_including_non_strings() {
        // `combo.models` is returned by reference, so a number survives.
        let combos = json!([{"name": "c", "models": ["m", 5, "n"]}]);
        assert_eq!(
            get_combo_models_from_data("c", Some(&combos)),
            Some(vec![json!("m"), json!(5), json!("n")])
        );
    }

    #[test]
    fn an_empty_models_array_is_not_a_combo() {
        let combos = json!([{"name": "c", "models": []}]);
        assert!(get_combo_models_from_data("c", Some(&combos)).is_none());
    }

    #[test]
    fn a_missing_name_or_data_resolves_to_none() {
        assert!(get_combo_models_from_data("c", None).is_none());
        let combos = json!([{"name": "other", "models": ["m"]}]);
        assert!(get_combo_models_from_data("c", Some(&combos)).is_none());
        let no_models = json!([{"name": "c"}]);
        assert!(get_combo_models_from_data("c", Some(&no_models)).is_none());
    }

    #[test]
    fn an_empty_choices_array_is_zero_content() {
        assert!(is_zero_content_response(&json!({"choices": []})));
    }

    #[test]
    fn a_choice_with_text_content_is_not_zero() {
        assert!(!is_zero_content_response(&json!({
            "choices": [{"message": {"content": "hi"}, "finish_reason": "stop"}]
        })));
    }

    #[test]
    fn blank_text_with_a_normal_finish_is_still_zero() {
        // No content, but `stop` makes `isNormalFinish` true and the extra
        // in_progress/incomplete check also fails -> not zero.
        assert!(!is_zero_content_response(&json!({
            "choices": [{"message": {"content": "   "}, "finish_reason": "stop"}]
        })));
        // Without a normal finish it is zero.
        assert!(is_zero_content_response(&json!({
            "choices": [{"message": {"content": ""}, "finish_reason": "in_progress"}]
        })));
        assert!(is_zero_content_response(&json!({
            "choices": [{"message": {}, "finish_reason": null}]
        })));
    }

    #[test]
    fn tool_calls_and_reasoning_both_count_as_content() {
        let with_calls = json!({
            "choices": [{"message": {"tool_calls": [{"id": "1"}]}, "finish_reason": "tool_calls"}]
        });
        assert!(!is_zero_content_response(&with_calls));

        let with_function_call = json!({
            "choices": [{"message": {"function_call": {"name": "f"}}, "finish_reason": "function_call"}]
        });
        assert!(!is_zero_content_response(&with_function_call));

        let with_reasoning = json!({
            "choices": [{"message": {"reasoning_content": "thinking"}}]
        });
        assert!(!is_zero_content_response(&with_reasoning));
    }

    #[test]
    fn the_delta_shape_is_read_when_message_is_absent() {
        let with_delta = json!({
            "choices": [{"delta": {"content": "x"}, "finish_reason": null}]
        });
        assert!(!is_zero_content_response(&with_delta));
    }

    #[test]
    fn the_anthropic_shape_is_inspected_independently() {
        // Text block with content -> not zero.
        assert!(!is_zero_content_response(&json!({
            "content": [{"type": "text", "text": "hello"}]
        })));
        // A tool_use block counts even with no text.
        assert!(!is_zero_content_response(&json!({
            "content": [{"type": "tool_use", "id": "t"}]
        })));
        // Empty content and no stop reason -> zero.
        assert!(is_zero_content_response(&json!({"content": []})));
        assert!(is_zero_content_response(
            &json!({"content": [{"type": "text", "text": " "}]})
        ));
        // Empty content but a real stop reason -> not zero.
        assert!(!is_zero_content_response(&json!({
            "content": [],
            "stop_reason": "end_turn"
        })));
        assert!(is_zero_content_response(&json!({
            "content": [],
            "stop_reason": "incomplete"
        })));
    }

    #[test]
    fn a_non_object_body_is_never_zero_content() {
        assert!(!is_zero_content_response(&json!(null)));
        assert!(!is_zero_content_response(&json!("text")));
        assert!(!is_zero_content_response(&json!(5)));
        assert!(!is_zero_content_response(&json!({})));
    }
}
