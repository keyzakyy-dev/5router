//! Port of `open-sse/translator/concerns/claudeMessage.js` (ADR-046).
//!
//! One function: `openAICompletionToClaudeMessage`. It needs both
//! `schema-translator` (block/role constants) and `finish-reason-core`
//! (`fromOpenAIFinish`), and `finish-reason-core` already depends on
//! `schema-translator` — so this lives in its own crate above both rather than
//! creating a cycle (ADR-046).

use serde_json::{json, Map, Value};

use finish_reason_core::from_openai_finish;

use schema_translator::blocks::{
    CLAUDE_BLOCK_TEXT, CLAUDE_BLOCK_THINKING, CLAUDE_BLOCK_TOOL_USE, RESPONSES_ITEM_MESSAGE,
};
use schema_translator::defaults::MODEL_FALLBACK;
use schema_translator::roles::ROLE_ASSISTANT;

/// `parseToolArguments(value)` — already-parsed objects pass through; a string
/// is parsed; `null`/missing/anything unparseable yields `{}`.
fn parse_tool_arguments(value: Option<&Value>) -> Value {
    let Some(value) = value else {
        return json!({});
    };
    if !js_truthy(value) {
        return json!({});
    }
    match value {
        // `typeof value === "object"` — an array passes through too.
        Value::Object(_) | Value::Array(_) => value.clone(),
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
        _ => json!({}),
    }
}

/// JS truthiness (`if (x)`). Local copy, per ADR-008.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `String(value)` for a JSON value.
fn js_string(v: &Value) -> String {
    js_number_core::js_string(v)
}

/// `openAICompletionToClaudeMessage(responseBody)`.
///
/// `now_ms` is `Date.now()`, injected (ADR-008 rule 5): it feeds the `toolu_`
/// and `msg_` fallback ids.
pub fn openai_completion_to_claude_message(response_body: &Value, now_ms: i64) -> Value {
    // `if (!responseBody?.choices?.[0]) return responseBody;`
    let Some(choice) = response_body
        .get("choices")
        .and_then(|c| c.get(0))
        .filter(|c| js_truthy(c))
    else {
        return response_body.clone();
    };

    let message = choice.get("message").cloned().unwrap_or_else(|| json!({}));
    let mut content: Vec<Value> = Vec::new();

    // `reasoning_content || provider_specific_fields.reasoning_content ||
    //  (typeof message.reasoning === "string" ? message.reasoning : "")`
    // The last branch is a `typeof === "string"` guard, so a non-string
    // `reasoning` (number, object) is ignored rather than forwarded.
    let reasoning: Option<Value> = message
        .get("reasoning_content")
        .filter(|v| js_truthy(v))
        .or_else(|| {
            message
                .get("provider_specific_fields")
                .and_then(|p| p.get("reasoning_content"))
                .filter(|v| js_truthy(v))
        })
        .or_else(|| match message.get("reasoning") {
            Some(v @ Value::String(s)) if !s.is_empty() => Some(v),
            _ => None,
        })
        .cloned();
    if let Some(reasoning) = reasoning {
        content.push(json!({
            "type": CLAUDE_BLOCK_THINKING,
            "thinking": reasoning.clone(),
        }));
    }

    if let Some(Value::String(text)) = message.get("content") {
        if !text.is_empty() {
            content.push(json!({
                "type": CLAUDE_BLOCK_TEXT,
                "text": text,
            }));
        }
    }

    // `for (const toolCall of message.tool_calls || [])`
    //
    // `for…of` accepts any iterable, so a **string** is walked character by
    // character — measured: `tool_calls: "notarray"` produces one `tool_use`
    // block per character, each with an empty name and `{}` input. Reproduced
    // rather than dropped, because it is observable output.
    let tool_call_items: Vec<Value> = match message.get("tool_calls") {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::String(s)) => s.chars().map(|c| Value::String(c.to_string())).collect(),
        _ => Vec::new(),
    };
    {
        for tool_call in &tool_call_items {
            let function = tool_call.get("function");
            let input = parse_tool_arguments(
                function
                    .and_then(|f| f.get("arguments"))
                    .or_else(|| tool_call.get("arguments")),
            );
            // `toolCall.id || \`toolu_${Date.now()}_${content.length}\``
            let id = tool_call
                .get("id")
                .filter(|v| js_truthy(v))
                .map(js_string)
                .unwrap_or_else(|| format!("toolu_{now_ms}_{}", content.len()));
            let name = function
                .and_then(|f| f.get("name"))
                .filter(|v| js_truthy(v))
                .or_else(|| tool_call.get("name").filter(|v| js_truthy(v)))
                .map(js_string)
                .unwrap_or_default();
            content.push(json!({
                "type": CLAUDE_BLOCK_TOOL_USE,
                "id": id,
                "name": name,
                "input": input,
            }));
        }
    }

    if content.is_empty() {
        content.push(json!({ "type": CLAUDE_BLOCK_TEXT, "text": "" }));
    }

    let usage = response_body
        .get("usage")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let usage_number = |a: &str, b: &str| -> Value {
        usage
            .get(a)
            .filter(|v| js_truthy(v))
            .or_else(|| usage.get(b).filter(|v| js_truthy(v)))
            .cloned()
            .unwrap_or_else(|| json!(0))
    };

    // `String(responseBody.id || \`msg_${Date.now()}\`).replace(/^chatcmpl-/, "")`
    let raw_id = match response_body.get("id") {
        Some(v) if js_truthy(v) => js_string(v),
        _ => format!("msg_{now_ms}"),
    };
    let id = raw_id
        .strip_prefix("chatcmpl-")
        .unwrap_or(&raw_id)
        .to_string();

    let model = match response_body.get("model") {
        Some(v) if js_truthy(v) => v.clone(),
        _ => Value::String(MODEL_FALLBACK.to_string()),
    };

    let mut out = Map::new();
    out.insert("id".into(), Value::String(id));
    out.insert(
        "type".into(),
        Value::String(RESPONSES_ITEM_MESSAGE.to_string()),
    );
    out.insert("role".into(), Value::String(ROLE_ASSISTANT.to_string()));
    out.insert("model".into(), model);
    out.insert("content".into(), Value::Array(content));
    out.insert(
        "stop_reason".into(),
        from_openai_finish(choice.get("finish_reason"), &Value::String("claude".into()))
            .unwrap_or(Value::Null),
    );
    out.insert("stop_sequence".into(), Value::Null);
    out.insert(
        "usage".into(),
        json!({
            "input_tokens": usage_number("prompt_tokens", "input_tokens"),
            "output_tokens": usage_number("completion_tokens", "output_tokens"),
        }),
    );
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    #[test]
    fn a_missing_choice_returns_the_body_unchanged() {
        for body in [
            json!({}),
            json!({"choices": []}),
            json!({"choices": [null]}),
        ] {
            assert_eq!(openai_completion_to_claude_message(&body, NOW), body);
        }
    }

    #[test]
    fn text_only_completion() {
        let out = openai_completion_to_claude_message(
            &json!({
                "id": "chatcmpl-abc",
                "model": "m",
                "choices": [{"message": {"content": "hi"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 4},
            }),
            NOW,
        );
        assert_eq!(out["id"], json!("abc"));
        assert_eq!(out["type"], json!("message"));
        assert_eq!(out["role"], json!("assistant"));
        assert_eq!(out["content"], json!([{"type": "text", "text": "hi"}]));
        assert_eq!(out["usage"], json!({"input_tokens": 3, "output_tokens": 4}));
        assert_eq!(out["stop_sequence"], Value::Null);
    }

    #[test]
    fn reasoning_and_tool_calls_keep_source_order() {
        let out = openai_completion_to_claude_message(
            &json!({
                "choices": [{
                    "message": {
                        "reasoning_content": "why",
                        "content": "text",
                        "tool_calls": [{
                            "id": "call_1",
                            "function": {"name": "f", "arguments": "{\"a\":1}"},
                        }],
                    },
                }],
            }),
            NOW,
        );
        assert_eq!(
            out["content"][0],
            json!({"type": "thinking", "thinking": "why"})
        );
        assert_eq!(out["content"][1], json!({"type": "text", "text": "text"}));
        assert_eq!(
            out["content"][2],
            json!({"type": "tool_use", "id": "call_1", "name": "f", "input": {"a": 1}})
        );
    }

    #[test]
    fn missing_tool_id_and_name_fall_back() {
        let out = openai_completion_to_claude_message(
            &json!({"choices": [{"message": {"tool_calls": [{"function": {"arguments": "{}"}}]}}]}),
            NOW,
        );
        assert_eq!(out["content"][0]["id"], json!(format!("toolu_{NOW}_0")));
        assert_eq!(out["content"][0]["name"], json!(""));
    }

    #[test]
    fn an_empty_message_gets_one_empty_text_block() {
        let out = openai_completion_to_claude_message(&json!({"choices": [{"message": {}}]}), NOW);
        assert_eq!(out["content"], json!([{"type": "text", "text": ""}]));
    }

    #[test]
    fn a_missing_id_becomes_the_msg_fallback() {
        let out = openai_completion_to_claude_message(&json!({"choices": [{}]}), NOW);
        assert_eq!(out["id"], json!(format!("msg_{NOW}")));
        assert_eq!(out["model"], json!(MODEL_FALLBACK));
    }

    #[test]
    fn unparseable_tool_arguments_become_an_empty_object() {
        let out = openai_completion_to_claude_message(
            &json!({"choices": [{"message": {"tool_calls": [
                {"id": "a", "function": {"name": "f", "arguments": "{bad"}},
            ]}}]}),
            NOW,
        );
        assert_eq!(out["content"][0]["input"], json!({}));
    }

    #[test]
    fn usage_falls_back_between_the_two_key_sets() {
        let out = openai_completion_to_claude_message(
            &json!({
                "choices": [{}],
                "usage": {"input_tokens": 7, "output_tokens": 8},
            }),
            NOW,
        );
        assert_eq!(out["usage"], json!({"input_tokens": 7, "output_tokens": 8}));
    }
}
