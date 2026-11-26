//! Port of the pure half of `open-sse/translator/concerns/toolCall.js` (ADR-043).
//!
//! Six of the module's eight exports. The other two are deliberately absent:
//!
//! * `ensureToolCallIds` and `fixMissingToolResponses` **mutate** their `body`
//!   argument in place and return it. That contract is not settled for Rust yet,
//!   so no API is offered for them.
//!
//! `fallbackToolCallId` was added in ADR-057: it reads `Date.now()`, so the
//! clock is injected the same way `unavailableResponse` and
//! `openAICompletionToClaudeMessage` do it.
//!
//! # Mapping from the JS exports
//!
//! | JS | Rust |
//! |---|---|
//! | `generateToolCallId(msgIndex, tcIndex, toolName)` | [`generate_tool_call_id`] |
//! | `getToolCallIds(msg)` | [`get_tool_call_ids`] |
//! | `hasToolResults(msg, toolCallIds)` | [`has_tool_results`] |
//! | `defaultClaudeToolType(tools)` | [`default_claude_tool_type`] |
//! | `shouldDefaultClaudeToolType(provider, finalFormat, tools, PROVIDERS)` | [`should_default_claude_tool_type`] |
//! | `fallbackToolCallId(index)` | [`fallback_tool_call_id`] |
//!
//! `FORMATS.CLAUDE` is a plain `"claude"` literal, so the Rust side takes the
//! `&str` rather than depending on `formats-core` for one constant.

use serde_json::{Map, Value};

#[cfg(test)]
use serde_json::json;

/// JS truthiness for the shapes JSON can carry.
///
/// Falsy: `null`, `false`, `0`, `-0`, `NaN`, `""`. Everything else is truthy —
/// including `[]` and `{}`. `NaN` cannot appear in parsed JSON, so it has no arm.
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `tool?.type` truthiness: missing and `null` are both falsy.
fn has_truthy_type(tool: &Value) -> bool {
    tool.get("type").is_some_and(is_truthy)
}

/// `fallbackToolCallId(index)` — `call_{index}_{now}` / `call_{now}`.
///
/// The index goes through a template literal, so it is `String(index)`, not a
/// number-specific render: `"x"` → `call_x_…`, `[1,2]` → `call_1,2_…`,
/// `null` → `call_null_…`. Only `undefined` (here `None`) drops the segment.
///
/// `now_ms` is `Date.now()`, injected.
pub fn fallback_tool_call_id(index: Option<&Value>, now_ms: i64) -> String {
    match index {
        Some(v) => format!("call_{}_{now_ms}", js_number_core::js_string(v)),
        None => format!("call_{now_ms}"),
    }
}

/// `generateToolCallId(msgIndex, tcIndex, toolName)`.
///
/// `call_msg{msg}_tc{tc}` plus `_{sanitized}` when `tool_name` is non-empty.
///
/// Three details that look accidental but are the source's behaviour:
///
/// 1. **The suffix is keyed on the *raw* name being non-empty**, not on the
///    sanitized result. `"ñ"` is truthy, so the `_` is emitted and the
///    sanitization then removes the character — giving a bare trailing
///    `call_msg1_tc2_`. A name that is already empty emits no `_` at all.
/// 2. **Only `[A-Za-z0-9_-]` survives.** `"a.b c/d"` becomes `"abcd"`.
/// 3. **Indices are not validated or coerced.** The source interpolates them
///    directly, so a fractional or negative index prints verbatim
///    (`generateToolCallId(1.7, -2, "t")` → `"call_msg1.7_tc-2_t"`). The Rust
///    signature takes `i64`, which covers every production call site (they pass
///    loop counters); the fractional and non-number inputs are outside the port.
pub fn generate_tool_call_id(msg_index: i64, tc_index: i64, tool_name: &str) -> String {
    let sanitized: String = tool_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if tool_name.is_empty() {
        format!("call_msg{msg_index}_tc{tc_index}")
    } else {
        format!("call_msg{msg_index}_tc{tc_index}_{sanitized}")
    }
}

/// `getToolCallIds(msg)` — the ids on an assistant message, in source order.
///
/// Returns `[]` for anything whose `role` is not `"assistant"`. It reads
/// `tool_calls[].id` (OpenAI shape) first, then `content[].id` for
/// `type: "tool_use"` blocks (Claude shape), so a message carrying both yields
/// both lists concatenated.
///
/// The ids are returned **verbatim**, whatever their JSON type: the source
/// pushes `tc.id` as-is, so `{"id": 123}` yields `[123]`, not `["123"]`. Ids
/// that are falsy (`""`, `null`, `0`, `false`) are skipped.
///
/// A `null` element inside `content` throws in JS (`block.type` on `null`); the
/// Rust side treats it as "no `tool_use`", which is the same answer the
/// surrounding loop produces for every non-matching block.
pub fn get_tool_call_ids(msg: &Value) -> Vec<Value> {
    let mut ids = Vec::new();
    if msg.get("role").and_then(Value::as_str) != Some("assistant") {
        return ids;
    }

    if let Some(Value::Array(calls)) = msg.get("tool_calls") {
        for call in calls {
            if let Some(id) = call.get("id").filter(|v| is_truthy(v)) {
                ids.push(id.clone());
            }
        }
    }

    if let Some(Value::Array(content)) = msg.get("content") {
        for block in content {
            let is_tool_use = block.get("type").and_then(Value::as_str) == Some("tool_use");
            if !is_tool_use {
                continue;
            }
            if let Some(id) = block.get("id").filter(|v| is_truthy(v)) {
                ids.push(id.clone());
            }
        }
    }

    ids
}

/// `hasToolResults(msg, toolCallIds)` — does this message carry a result for any
/// of `tool_call_ids`?
///
/// Two shapes: an OpenAI `role: "tool"` message with a matching `tool_call_id`,
/// or a Claude `role: "user"` message with a `tool_result` block whose
/// `tool_use_id` matches. Membership is `Array.prototype.includes`, which is
/// SameValueZero — so the comparison is on JSON values, and a string id never
/// equals a numeric one (`"1"` does not match `1`).
///
/// An empty id list is `false` without inspecting the message, exactly like the
/// source's `!toolCallIds.length` early return.
pub fn has_tool_results(msg: &Value, tool_call_ids: &[Value]) -> bool {
    if tool_call_ids.is_empty() {
        return false;
    }

    let role = msg.get("role").and_then(Value::as_str);
    if role == Some("tool") {
        if let Some(id) = msg.get("tool_call_id").filter(|v| is_truthy(v)) {
            return tool_call_ids.contains(id);
        }
    }

    if role == Some("user") {
        if let Some(Value::Array(content)) = msg.get("content") {
            for block in content {
                if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                    continue;
                }
                let Some(id) = block.get("tool_use_id").filter(|v| is_truthy(v)) else {
                    continue;
                };
                if tool_call_ids.contains(id) {
                    return true;
                }
            }
        }
    }

    false
}

/// `defaultClaudeToolType(tools)` — every tool without a truthy `type` gets
/// `type: "custom"`.
///
/// The source builds `{ ...tool, type: "custom" }`, so the spread runs first and
/// the override last. That ordering is what makes a falsy `type` (`null`, `""`,
/// `0`, `false`) get replaced instead of surviving — writing it the other way
/// round would keep `type: null`.
///
/// A non-array input is returned unchanged (the same value, not a copy). For an
/// array, a new array is always produced, but elements that already have a
/// truthy `type` are passed through **by reference** in JS; here they are cloned,
/// which JSON cannot distinguish.
///
/// Spreading a non-object uses JS object-spread semantics, reproduced here:
///
/// * an array spreads to its indices (`[[1,2]]` → `{"0":1,"1":2,...}`),
/// * a string spreads to its **UTF-16 code units** (`"ab"` → `{"0":"a","1":"b"}`),
/// * `null`, booleans and numbers spread to nothing (`[123]` → `{"type":"custom"}`).
///
/// Strings containing astral characters split into lone surrogates in JS
/// (`"🙂"` → two half-code-unit keys). Those are not representable in a Rust
/// `String`, so such an element is emitted with no index keys; production never
/// passes a bare string here — `tools` is always an array of objects.
pub fn default_claude_tool_type(tools: &Value) -> Value {
    let Value::Array(items) = tools else {
        return tools.clone();
    };

    let mapped = items
        .iter()
        .map(|tool| {
            if has_truthy_type(tool) {
                return tool.clone();
            }
            let mut object = spread_to_object(tool);
            object.insert("type".into(), Value::String("custom".into()));
            Value::Object(object)
        })
        .collect();

    Value::Array(mapped)
}

/// `{ ...value }` for the JSON shapes the source can spread.
fn spread_to_object(value: &Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map.clone(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        Value::String(s) => s
            .chars()
            // A char above the BMP is one code point but two UTF-16 units; the
            // source keys each unit separately. Only the units that form valid
            // single-unit strings can be represented, so such a char is skipped.
            .filter(|c| (*c as u32) <= 0xFFFF)
            .enumerate()
            .map(|(i, c)| (i.to_string(), Value::String(c.to_string())))
            .collect(),
        Value::Null | Value::Bool(_) | Value::Number(_) => Map::new(),
    }
}

/// `shouldDefaultClaudeToolType(provider, finalFormat, tools, PROVIDERS)`.
///
/// True only when all four hold: the format is exactly `"claude"`, `tools` is an
/// array, and the provider entry carries `quirks.requireClaudeToolType === true`.
///
/// `PROVIDERS` is a parameter, not a global — that is already how the source
/// signature reads, and it is what lets the crosscheck pass a synthetic table.
/// A missing provider, a `null`/non-object `quirks`, or a non-boolean
/// `requireClaudeToolType` all yield `false`; only a literal `true` opts in.
pub fn should_default_claude_tool_type(
    provider: &str,
    final_format: &str,
    tools: &Value,
    providers: &Value,
) -> bool {
    if final_format != "claude" {
        return false;
    }
    if !tools.is_array() {
        return false;
    }
    providers
        .get(provider)
        .and_then(|entry| entry.get("quirks"))
        .and_then(|quirks| quirks.get("requireClaudeToolType"))
        .and_then(Value::as_bool)
        == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_tool_call_id_renders_the_index_like_a_template_literal() {
        // Values from `node -e 'f(null), f("x"), f(1.5)'` with the clock at 0.
        assert_eq!(fallback_tool_call_id(None, 0), "call_0");
        assert_eq!(fallback_tool_call_id(Some(&json!(null)), 0), "call_null_0");
        assert_eq!(fallback_tool_call_id(Some(&json!("x")), 0), "call_x_0");
        assert_eq!(fallback_tool_call_id(Some(&json!(1.5)), 0), "call_1.5_0");
        assert_eq!(fallback_tool_call_id(Some(&json!([1, 2])), 0), "call_1,2_0");
        assert_eq!(fallback_tool_call_id(Some(&json!(true)), 0), "call_true_0");
    }

    #[test]
    fn tool_call_id_sanitizes_and_keeps_the_underscore() {
        assert_eq!(generate_tool_call_id(0, 0, ""), "call_msg0_tc0");
        assert_eq!(generate_tool_call_id(1, 2, "bash"), "call_msg1_tc2_bash");
        assert_eq!(generate_tool_call_id(1, 2, "a.b c/d"), "call_msg1_tc2_abcd");
        // Truthy non-ASCII keeps the separator even though nothing survives it.
        assert_eq!(generate_tool_call_id(1, 2, "ñ"), "call_msg1_tc2_");
        assert_eq!(generate_tool_call_id(1, 7, "_-"), "call_msg1_tc7__-");
        // Negative indices print verbatim.
        assert_eq!(generate_tool_call_id(-1, -2, "t"), "call_msg-1_tc-2_t");
    }

    #[test]
    fn tool_ids_read_both_shapes_in_order() {
        let both = json!({
            "role": "assistant",
            "tool_calls": [{"id": "a"}, {}, {"id": ""}],
            "content": [{"type": "tool_use", "id": "b"}, {"type": "text", "id": "z"}],
        });
        assert_eq!(get_tool_call_ids(&both), vec![json!("a"), json!("b")]);

        assert!(get_tool_call_ids(&json!({"role": "user"})).is_empty());
        assert!(get_tool_call_ids(&json!({"role": "assistant"})).is_empty());
        assert!(get_tool_call_ids(&json!({"role": "assistant", "tool_calls": "x"})).is_empty());
        // Ids keep their JSON type.
        assert_eq!(
            get_tool_call_ids(&json!({"role": "assistant", "tool_calls": [{"id": 123}]})),
            vec![json!(123)]
        );
    }

    #[test]
    fn tool_results_match_by_value_not_by_coercion() {
        let ids = vec![json!("a")];
        assert!(has_tool_results(
            &json!({"role": "tool", "tool_call_id": "a"}),
            &ids
        ));
        assert!(!has_tool_results(
            &json!({"role": "tool", "tool_call_id": ""}),
            &ids
        ));
        assert!(!has_tool_results(&json!({"role": "tool"}), &ids));
        assert!(!has_tool_results(&Value::Null, &ids));
        assert!(has_tool_results(
            &json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "a"}]}),
            &ids
        ));
        assert!(!has_tool_results(
            &json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "b"}]}),
            &ids
        ));
        // Empty list short-circuits before the message is inspected.
        assert!(!has_tool_results(
            &json!({"role": "tool", "tool_call_id": "a"}),
            &[]
        ));
        // SameValueZero, not string coercion.
        assert!(!has_tool_results(
            &json!({"role": "tool", "tool_call_id": "1"}),
            &[json!(1)]
        ));
        assert!(has_tool_results(
            &json!({"role": "tool", "tool_call_id": 123}),
            &[json!(123)]
        ));
    }

    #[test]
    fn claude_tool_type_defaults_only_falsy_types() {
        assert_eq!(
            default_claude_tool_type(&json!([{"type": "bash"}, {"name": "x"}])),
            json!([{"type": "bash"}, {"name": "x", "type": "custom"}])
        );
        for falsy in [json!(null), json!(""), json!(0), json!(false)] {
            assert_eq!(
                default_claude_tool_type(&json!([{"type": falsy}])),
                json!([{"type": "custom"}]),
                "{falsy}"
            );
        }
        // Truthy non-string types survive untouched.
        assert_eq!(
            default_claude_tool_type(&json!([{"type": []}])),
            json!([{"type": []}])
        );
        // Non-arrays come back unchanged.
        for passthrough in [json!(null), json!("str"), json!({}), json!(5)] {
            assert_eq!(default_claude_tool_type(&passthrough), passthrough);
        }
    }

    #[test]
    fn claude_tool_type_spread_matches_object_spread() {
        // Arrays spread to indices; primitives spread to nothing.
        assert_eq!(
            default_claude_tool_type(&json!([[1, 2]])),
            json!([{"0": 1, "1": 2, "type": "custom"}])
        );
        assert_eq!(
            default_claude_tool_type(&json!([123])),
            json!([{"type": "custom"}])
        );
        assert_eq!(
            default_claude_tool_type(&json!(["ab"])),
            json!([{"0": "a", "1": "b", "type": "custom"}])
        );
    }

    #[test]
    fn should_default_needs_all_four_conditions() {
        let providers = json!({
            "minimax": {"quirks": {"requireClaudeToolType": true}},
            "other": {"quirks": {}},
            "plain": {},
            "nullquirks": {"quirks": null},
        });
        let tools = json!([{}]);
        assert!(should_default_claude_tool_type(
            "minimax", "claude", &tools, &providers
        ));
        assert!(!should_default_claude_tool_type(
            "minimax", "openai", &tools, &providers
        ));
        assert!(!should_default_claude_tool_type(
            "minimax", "CLAUDE", &tools, &providers
        ));
        assert!(!should_default_claude_tool_type(
            "other", "claude", &tools, &providers
        ));
        assert!(!should_default_claude_tool_type(
            "plain", "claude", &tools, &providers
        ));
        assert!(!should_default_claude_tool_type(
            "missing", "claude", &tools, &providers
        ));
        assert!(!should_default_claude_tool_type(
            "nullquirks",
            "claude",
            &tools,
            &providers
        ));
        // Tools must be an array, but an empty one still qualifies.
        assert!(should_default_claude_tool_type(
            "minimax",
            "claude",
            &json!([]),
            &providers
        ));
        assert!(!should_default_claude_tool_type(
            "minimax",
            "claude",
            &Value::Null,
            &providers
        ));
        assert!(!should_default_claude_tool_type(
            "minimax",
            "claude",
            &json!({}),
            &providers
        ));
        // No providers table at all.
        assert!(!should_default_claude_tool_type(
            "minimax",
            "claude",
            &tools,
            &Value::Null
        ));
    }
}
