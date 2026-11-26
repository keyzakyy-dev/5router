//! Port of `open-sse/utils/toolDeduper.js` (ADR-023).
//!
//! One export: `dedupe_tools(tools, opts)` → [`DedupeResult`]. The only
//! production caller is `open-sse/handlers/chatCore.js:234`.
//!
//! # No mutation
//!
//! The source mutates `opts.messages` in place (`block.content = kept`). The
//! Rust API returns the cleaned `messages` in [`DedupeResult`] instead, and the
//! caller must use that value. See ADR-023. `messages` is `None` when the
//! source's `messages` was absent or not an array — nothing to clean.
//!
//! # `getToolName` is not a string
//!
//! ```js
//! t?.name || t?.function?.name || ""
//! ```
//!
//! returns the **value**, not its string form: a tool named `7` keeps the
//! number `7`. Everything downstream therefore works on values:
//! * `Set` membership is SameValueZero — `7` dedupes against `7`, not `"7"`.
//! * `name === pattern` is strict — a number never equals a string.
//! * `RegExp.test(name)` coerces, but only reachable when `name` is truthy and
//!   non-string, and no pattern can then match in practice; [`matches`]
//!   reproduces the coercion anyway.
//!
//! An empty name (`""`, `0`, `null`, missing) makes the DeepSeek dedup skip the
//! tool entirely (`if (!n) continue`), so two nameless tools are both kept.
//!
//! # Prefix rules
//!
//! The two `RegExp` entries are plain case-sensitive prefixes. ADR-023 records
//! the equivalence proof; [`matches`] compares with `starts_with`, not a regex
//! engine.

use model_helpers_core::is_deepseek_model;
use schema_translator::{CLAUDE_BLOCK_TEXT, CLAUDE_BLOCK_TOOL_REFERENCE, CLAUDE_BLOCK_TOOL_RESULT};
use serde_json::{Map, Value};

/// One entry of `DEDUP_RULES`, split into the source's exact strings and its
/// `/^…/` regex prefixes. Both lists are matched case-sensitively.
pub struct DedupRule {
    pub trigger_exact: &'static [&'static str],
    pub trigger_prefixes: &'static [&'static str],
    pub strip_exact: &'static [&'static str],
    pub strip_prefixes: &'static [&'static str],
}

/// `DEDUP_RULES`, in source order.
///
/// The browsermcp rule's **trigger** is a regex (`/^mcp__browsermcp__/`), not a
/// string, so it is a prefix like its strip entry (ADR-023).
pub const DEDUP_RULES: [DedupRule; 3] = [
    DedupRule {
        trigger_exact: &["mcp__exa__web_search_exa", "mcp__exa__web_fetch_exa"],
        trigger_prefixes: &[],
        strip_exact: &["WebSearch", "WebFetch", "mcp__workspace__web_fetch"],
        strip_prefixes: &[],
    },
    DedupRule {
        trigger_exact: &["mcp__tavily__tavily_search", "mcp__tavily__tavily_extract"],
        trigger_prefixes: &[],
        strip_exact: &["WebSearch", "WebFetch", "mcp__workspace__web_fetch"],
        strip_prefixes: &[],
    },
    DedupRule {
        trigger_exact: &[],
        trigger_prefixes: &["mcp__browsermcp__"],
        strip_exact: &[],
        strip_prefixes: &["mcp__Claude_in_Chrome__"],
    },
];

/// `dedupeTools`'s result: `{ tools, stripped }` plus the cleaned `messages`.
///
/// `tools` is a `Value`, not a `Vec`, because the source returns its input
/// **unchanged** when it is not an array (`dedupeTools(null)` → `tools: null`).
pub struct DedupeResult {
    pub tools: Value,
    pub stripped: Vec<Value>,
    /// The cleaned messages, or `None` when the source had none to clean.
    pub messages: Option<Value>,
    /// True when the source would have returned its input array unchanged
    /// (`toStrip.size === 0 && toDrop.size === 0`).
    pub unchanged: bool,
}

impl DedupeResult {
    /// The result as the source returns it, for comparison and for callers that
    /// need the plain JS shape.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("tools".into(), self.tools.clone());
        m.insert("stripped".into(), Value::Array(self.stripped.clone()));
        Value::Object(m)
    }
}

/// JS truthiness.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `String(value)` — only used where the source coerces (the regex branch).
fn js_coerce_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_coerce_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// SameValueZero — `Set` and `Set#has`.
fn same_value_zero(a: &Value, b: &Value) -> bool {
    if let (Value::Number(x), Value::Number(y)) = (a, b) {
        let (x, y) = (x.as_f64(), y.as_f64());
        return match (x, y) {
            (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
            _ => false,
        };
    }
    a == b
}

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

/// `getToolName(t)` — `t?.name || t?.function?.name || ""`.
pub fn tool_name_of(tool: &Value) -> Value {
    if let Some(name) = get(tool, "name") {
        if js_truthy(name) {
            return name.clone();
        }
    }
    if let Some(name) = get(get(tool, "function").unwrap_or(&Value::Null), "name") {
        if js_truthy(name) {
            return name.clone();
        }
    }
    Value::String(String::new())
}

/// `matches(name, pattern)`.
///
/// A string pattern is `===` (strict, so a numeric name never matches); a
/// prefix pattern is `starts_with` after the coercion a `RegExp.test` would do.
/// The source's `pattern instanceof RegExp ? pattern.test(name) : false` also
/// returns `false` for any other pattern type, which no rule uses.
fn matches(name: &Value, exact: Option<&str>, prefixes: &[&str]) -> bool {
    if let Some(pattern) = exact {
        return name.as_str() == Some(pattern);
    }
    let text = js_coerce_string(name);
    prefixes.iter().any(|p| text.starts_with(p))
}

/// Replace `tool_reference` blocks naming a stripped tool.
///
/// Returns the number of references removed and the cleaned messages. Mirrors
/// the source exactly: a `tool_result` whose content becomes empty gets a single
/// text block listing every removed tool, joined with `\n`.
fn clean_stripped_tool_references(messages: &Value, stripped: &[Value]) -> (usize, Value) {
    let Value::Array(msgs) = messages else {
        return (0, messages.clone());
    };
    if stripped.is_empty() {
        return (0, messages.clone());
    }

    let mut cleaned = 0usize;
    let mut out_msgs = Vec::with_capacity(msgs.len());
    for msg in msgs {
        let Some(msg_obj) = msg.as_object() else {
            out_msgs.push(msg.clone());
            continue;
        };
        let Some(Value::Array(content)) = msg_obj.get("content") else {
            out_msgs.push(msg.clone());
            continue;
        };

        let mut out_blocks = Vec::with_capacity(content.len());
        let mut msg_touched = false;
        for block in content {
            let Some(block_obj) = block.as_object() else {
                out_blocks.push(block.clone());
                continue;
            };
            if block_obj.get("type").and_then(Value::as_str) != Some(CLAUDE_BLOCK_TOOL_RESULT) {
                out_blocks.push(block.clone());
                continue;
            }
            let Some(Value::Array(parts)) = block_obj.get("content") else {
                out_blocks.push(block.clone());
                continue;
            };

            let mut kept = Vec::with_capacity(parts.len());
            let mut removed_names: Vec<Value> = Vec::new();
            for part in parts {
                let is_stripped_ref = get(part, "type").and_then(Value::as_str)
                    == Some(CLAUDE_BLOCK_TOOL_REFERENCE)
                    && get(part, "tool_name")
                        .is_some_and(|n| stripped.iter().any(|s| same_value_zero(s, n)));
                if is_stripped_ref {
                    removed_names.push(get(part, "tool_name").cloned().unwrap_or(Value::Null));
                } else {
                    kept.push(part.clone());
                }
            }
            if removed_names.is_empty() {
                out_blocks.push(block.clone());
                continue;
            }
            cleaned += removed_names.len();
            msg_touched = true;

            let new_content = if kept.is_empty() {
                let text = removed_names
                    .iter()
                    .map(|n| format!("[Tool {} is unavailable]", js_coerce_string(n)))
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut note = Map::new();
                note.insert("type".into(), Value::String(CLAUDE_BLOCK_TEXT.to_string()));
                note.insert("text".into(), Value::String(text));
                Value::Array(vec![Value::Object(note)])
            } else {
                Value::Array(kept)
            };

            let mut new_block = block_obj.clone();
            new_block.insert("content".into(), new_content);
            out_blocks.push(Value::Object(new_block));
        }

        if msg_touched {
            let mut new_msg = msg_obj.clone();
            new_msg.insert("content".into(), Value::Array(out_blocks));
            out_msgs.push(Value::Object(new_msg));
        } else {
            out_msgs.push(msg.clone());
        }
    }
    (cleaned, Value::Array(out_msgs))
}

/// `dedupeTools(tools, opts)`.
///
/// `opts` is the source's options object: `{ clientTool, model, messages }`.
/// Absent fields behave as `undefined` — `clientTool` must be exactly
/// `"claude"` for the MCP rules, and a model without `deepseek-` never dedupes.
pub fn dedupe_tools(tools: &Value, opts: &Value) -> DedupeResult {
    let empty: Vec<Value> = Vec::new();
    let tool_list: &Vec<Value> = match tools {
        Value::Array(items) => items,
        _ => &empty,
    };
    let messages = get(opts, "messages").filter(|m| m.is_array()).cloned();

    if tool_list.is_empty() {
        return DedupeResult {
            tools: tools.clone(),
            stripped: Vec::new(),
            messages,
            unchanged: true,
        };
    }

    let names: Vec<Value> = tool_list.iter().map(tool_name_of).collect();

    // toStrip, in the order a Set would keep them (insertion order).
    let mut to_strip: Vec<Value> = Vec::new();
    let client_tool = get(opts, "clientTool");
    if client_tool.and_then(Value::as_str) == Some("claude") {
        for rule in DEDUP_RULES.iter() {
            let has_trigger = names.iter().any(|n| {
                rule.trigger_exact.iter().any(|p| matches(n, Some(p), &[]))
                    || matches(n, None, rule.trigger_prefixes)
            });
            if !has_trigger {
                continue;
            }
            for n in &names {
                let hit = matches(n, None, rule.strip_prefixes)
                    || rule.strip_exact.iter().any(|p| matches(n, Some(p), &[]));
                if hit && !to_strip.iter().any(|s| same_value_zero(s, n)) {
                    to_strip.push(n.clone());
                }
            }
        }
    }

    // toDrop: indices of duplicate same-name tools (DeepSeek only).
    let mut to_drop: Vec<usize> = Vec::new();
    if is_deepseek_model(get(opts, "model").unwrap_or(&Value::Null)) {
        let mut seen: Vec<Value> = Vec::new();
        for (i, n) in names.iter().enumerate() {
            if !js_truthy(n) {
                continue;
            }
            if seen.iter().any(|s| same_value_zero(s, n)) {
                to_drop.push(i);
            } else {
                seen.push(n.clone());
            }
        }
    }

    if to_strip.is_empty() && to_drop.is_empty() {
        return DedupeResult {
            tools: tools.clone(),
            stripped: Vec::new(),
            messages,
            unchanged: true,
        };
    }

    let messages = messages.map(|m| clean_stripped_tool_references(&m, &to_strip).1);

    let out: Vec<Value> = tool_list
        .iter()
        .enumerate()
        .filter(|(i, t)| {
            !to_drop.contains(i)
                && !to_strip
                    .iter()
                    .any(|s| same_value_zero(s, &tool_name_of(t)))
        })
        .map(|(_, t)| t.clone())
        .collect();

    // `stripped` = dropped names (in index order) then stripped names (in
    // first-seen order), duplicates included.
    let mut stripped: Vec<Value> = to_drop
        .iter()
        .map(|i| tool_name_of(&tool_list[*i]))
        .collect();
    stripped.extend(to_strip.iter().cloned());

    DedupeResult {
        tools: Value::Array(out),
        stripped,
        messages,
        unchanged: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tools_of(r: &DedupeResult) -> &Vec<Value> {
        r.tools.as_array().expect("array tools")
    }

    fn names(r: &DedupeResult) -> Vec<String> {
        tools_of(r)
            .iter()
            .map(|t| tool_name_of(t).as_str().unwrap_or("?").to_string())
            .collect()
    }

    #[test]
    fn mcp_rules_are_claude_only() {
        let tools = json!([
            {"name": "mcp__exa__web_search_exa"},
            {"name": "WebSearch"},
            {"name": "Bash"}
        ]);
        let claude = dedupe_tools(&tools, &json!({"clientTool": "claude"}));
        assert_eq!(names(&claude), ["mcp__exa__web_search_exa", "Bash"]);
        assert_eq!(claude.stripped, vec![json!("WebSearch")]);

        let codex = dedupe_tools(&tools, &json!({"clientTool": "codex"}));
        assert_eq!(names(&codex).len(), 3);
        assert!(codex.stripped.is_empty());
    }

    #[test]
    fn exact_triggers_are_case_sensitive() {
        let tools = json!([{"name": "MCP__EXA__WEB_SEARCH_EXA"}, {"name": "WebSearch"}]);
        let r = dedupe_tools(&tools, &json!({"clientTool": "claude"}));
        assert_eq!(names(&r).len(), 2);
    }

    #[test]
    fn deepseek_dedup_keeps_first() {
        let tools = json!([{"name": "Bash", "d": 1}, {"name": "Bash", "d": 2}]);
        let r = dedupe_tools(&tools, &json!({"model": "deepseek-v4-flash"}));
        assert_eq!(tools_of(&r).len(), 1);
        assert_eq!(tools_of(&r)[0]["d"], json!(1));
        assert_eq!(r.stripped, vec![json!("Bash")]);
    }

    #[test]
    fn nameless_tools_are_not_deduped() {
        let tools = json!([{"name": ""}, {"name": ""}]);
        let r = dedupe_tools(&tools, &json!({"model": "deepseek-v4-flash"}));
        assert_eq!(tools_of(&r).len(), 2);
        assert!(r.stripped.is_empty());
    }

    #[test]
    fn function_shape_names_dedup() {
        let tools = json!([
            {"type": "function", "function": {"name": "Bash"}},
            {"type": "function", "function": {"name": "Bash"}}
        ]);
        let r = dedupe_tools(&tools, &json!({"model": "deepseek-v4-flash"}));
        assert_eq!(tools_of(&r).len(), 1);
    }

    #[test]
    fn stripped_order_is_drop_then_strip_with_duplicates() {
        let tools = json!([
            {"name": "mcp__exa__web_fetch_exa"},
            {"name": "WebSearch"},
            {"name": "WebSearch"}
        ]);
        let r = dedupe_tools(
            &tools,
            &json!({"clientTool": "claude", "model": "deepseek-r1"}),
        );
        assert_eq!(r.stripped, vec![json!("WebSearch"), json!("WebSearch")]);
    }

    #[test]
    fn tool_references_are_replaced_with_a_note() {
        let messages = json!([{
            "content": [{
                "type": "tool_result",
                "content": [{"type": "tool_reference", "tool_name": "WebSearch"}]
            }]
        }]);
        let tools = json!([{"name": "mcp__exa__web_search_exa"}, {"name": "WebSearch"}]);
        let r = dedupe_tools(
            &tools,
            &json!({"clientTool": "claude", "messages": messages}),
        );
        assert_eq!(
            r.messages.unwrap()[0]["content"][0]["content"],
            json!([{"type": "text", "text": "[Tool WebSearch is unavailable]"}])
        );
        // The caller's own value is untouched.
        assert_eq!(
            messages[0]["content"][0]["content"][0]["type"],
            json!("tool_reference")
        );
    }

    #[test]
    fn dedupe_only_does_not_touch_messages() {
        let messages = json!([{"content": [{"type": "tool_result", "content": []}]}]);
        let tools = json!([{"name": "A"}, {"name": "A"}]);
        let r = dedupe_tools(
            &tools,
            &json!({"model": "deepseek-r1", "messages": messages}),
        );
        assert_eq!(r.messages.unwrap(), messages);
    }

    #[test]
    fn null_and_empty_inputs_follow_the_source() {
        let r = dedupe_tools(&Value::Null, &json!({}));
        assert_eq!(r.tools, Value::Null);
        assert!(r.stripped.is_empty());
        assert!(r.unchanged);

        let r = dedupe_tools(&json!([]), &json!({}));
        assert!(r.unchanged);
    }
}
