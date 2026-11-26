//! Port of `open-sse/translator/concerns/kiroConversation.js` (ADR-081).
//!
//! Produces a **strict** Kiro conversation: alternating user/assistant turns,
//! a current user message, one-to-one tool use/result pairs, and tool specs only
//! on the current message.
//!
//! | JS | Rust |
//! |---|---|
//! | `normalizeKiroToolSpecs(tools)` | [`normalize_kiro_tool_specs`] |
//! | `kiroEmptyUserContent(hasToolResults)` | [`kiro_empty_user_content`] |
//! | `validateKiroConversation(history, current, specs)` | [`validate_kiro_conversation`] |
//! | `canonicalizeKiroConversation({…})` | [`canonicalize_kiro_conversation`] |
//!
//! # Mutation
//!
//! The source mutates its turns and its input `nameMap`/`usedNames` sets in
//! place. Every pass here mutates the same `Value`s in the same order, and the
//! `nameMap` is threaded through as a `&mut Vec` like the JS `Map` — the caller
//! sees the same insertions it would have seen from JS.
//!
//! # Two cloning rules that look alike and are not
//!
//! `clone(value)` is `JSON.parse(JSON.stringify(value))`: a **null/undefined**
//! input comes back untouched, everything else round-trips through JSON.
//! `text(value)` is different — a string passes through, `null`/`undefined`
//! becomes `""`, and anything else is `JSON.stringify`d.

use serde_json::{json, Map, Value};

use super::kiro_constants::{
    KIRO_TOOL_DESCRIPTION_MAX_LENGTH, KIRO_TOOL_ID_MAX_LENGTH, KIRO_TOOL_NAME_MAX_LENGTH,
};

/// `KIRO_TOOL_RESULTS_PLACEHOLDER`.
pub const KIRO_TOOL_RESULTS_PLACEHOLDER: &str = "Tool results provided.";
/// `KIRO_EMPTY_USER_PLACEHOLDER`.
pub const KIRO_EMPTY_USER_PLACEHOLDER: &str = "continue";

/// `kiroEmptyUserContent(hasToolResults)`.
pub fn kiro_empty_user_content(has_tool_results: bool) -> &'static str {
    if has_tool_results {
        KIRO_TOOL_RESULTS_PLACEHOLDER
    } else {
        KIRO_EMPTY_USER_PLACEHOLDER
    }
}

/// `clone(value)` — `null`/`undefined` untouched, everything else JSON-copied.
fn js_clone(value: &Value) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    value.clone()
}

/// `text(value)`.
fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => String::new(),
        Some(other) => js_number_core::js_json_stringify(other),
    }
}

/// `appendText(target, extra)` — `undefined`/`""` add nothing; a missing
/// `content` is falsy, so the extra becomes the whole content.
fn append_text(target: &mut Map<String, Value>, extra: &str) {
    if extra.is_empty() {
        return;
    }
    let has_content = target.get("content").is_some_and(js_truthy);
    if has_content {
        let current = text(target.get("content"));
        target.insert(
            "content".into(),
            Value::String(format!("{current}\n\n{extra}")),
        );
    } else {
        target.insert("content".into(), Value::String(extra.to_string()));
    }
}

/// `trimCodePoints(value, limit)` — counts **code points**, not bytes.
fn trim_code_points(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

/// `String.prototype.trim` for the characters a tool name can carry.
fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| {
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
}

/// `uniqueName(rawName, index, usedNames)`. Suffixes on collision.
fn unique_name(raw_name: Option<&Value>, index: usize, used_names: &mut Vec<String>) -> String {
    let raw = match raw_name {
        Some(Value::String(s)) => s.clone(),
        Some(other) => js_number_core::js_string(other),
        None => String::new(),
    };
    let cleaned: String = js_trim(&raw)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stripped = js_trim_starts_ends(&cleaned);
    let seed = if stripped.is_empty() {
        format!("tool_{}", index + 1)
    } else {
        stripped.to_string()
    };
    let base = trim_code_points(&seed, KIRO_TOOL_NAME_MAX_LENGTH);

    let mut candidate = base.clone();
    let mut suffix = 2;
    while used_names.contains(&candidate) {
        let tail = format!("_{suffix}");
        suffix += 1;
        let keep = KIRO_TOOL_NAME_MAX_LENGTH - tail.chars().count();
        candidate = trim_code_points(&base, keep) + &tail;
    }
    used_names.push(candidate.clone());
    candidate
}

/// `.replace(/^_+|_+$/g, "")`.
fn js_trim_starts_ends(value: &str) -> &str {
    value.trim_matches('_')
}

/// `cleanSchemaValue(value)` — drops `additionalProperties` at every level and
/// an empty `required` array.
fn clean_schema_value(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(clean_schema_value).collect()),
        Value::Object(map) => {
            let mut cleaned = Map::new();
            for (key, child) in map {
                if key == "additionalProperties" {
                    continue;
                }
                if key == "required" && child.as_array().is_some_and(|a| a.is_empty()) {
                    continue;
                }
                cleaned.insert(key.clone(), clean_schema_value(child));
            }
            Value::Object(cleaned)
        }
        other => other.clone(),
    }
}

/// `normalizeRootSchema(schema)`.
fn normalize_root_schema(schema: Option<&Value>) -> Value {
    let seed = match schema {
        Some(value) if value.is_object() => js_clone(value),
        _ => json!({}),
    };
    let mut cleaned = match clean_schema_value(&seed) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    cleaned.insert("type".into(), json!("object"));

    let properties_ok = matches!(cleaned.get("properties"), Some(Value::Object(_)));
    if !properties_ok {
        cleaned.insert("properties".into(), json!({}));
    }

    if let Some(Value::Array(required)) = cleaned.get("required").cloned() {
        let properties = cleaned
            .get("properties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut seen: Vec<String> = Vec::new();
        for name in &required {
            let Some(name) = name.as_str() else {
                continue;
            };
            // `Object.hasOwn` — an own property only, never the prototype chain.
            if !properties.contains_key(name) {
                continue;
            }
            if !seen.iter().any(|s| s == name) {
                seen.push(name.to_string());
            }
        }
        if seen.is_empty() {
            cleaned.shift_remove("required");
        } else {
            cleaned.insert(
                "required".into(),
                Value::Array(seen.into_iter().map(Value::String).collect()),
            );
        }
    }

    Value::Object(cleaned)
}

/// `{ specs, nameMap }` from [`normalize_kiro_tool_specs`].
pub struct NormalizedToolSpecs {
    pub specs: Vec<Value>,
    /// The source's `Map<string, string>`, in insertion order.
    pub name_map: Vec<(String, String)>,
}

/// `normalizeKiroToolSpecs(tools)`.
pub fn normalize_kiro_tool_specs(tools: Option<&Value>) -> NormalizedToolSpecs {
    let mut specs: Vec<Value> = Vec::new();
    let mut name_map: Vec<(String, String)> = Vec::new();
    let mut used_names: Vec<String> = Vec::new();

    let empty: Vec<Value> = Vec::new();
    let tools = match tools {
        Some(Value::Array(items)) => items,
        _ => &empty,
    };

    for (index, tool) in tools.iter().enumerate() {
        if !tool.is_object() {
            continue;
        }
        // `tool.function?.name ?? tool.name`
        let raw_name = tool
            .get("function")
            .and_then(|f| f.get("name"))
            .filter(|v| *v != &Value::Null)
            .or_else(|| tool.get("name").filter(|v| *v != &Value::Null));
        let Some(Value::String(raw_name_text)) = raw_name else {
            continue;
        };
        if js_trim(raw_name_text).is_empty() {
            continue;
        }

        // A repeated definition with the same source name is the same tool.
        if name_map.iter().any(|(key, _)| key == raw_name_text) {
            continue;
        }
        let name = unique_name(
            Some(&Value::String(raw_name_text.clone())),
            index,
            &mut used_names,
        );
        name_map.push((raw_name_text.clone(), name.clone()));

        let fallback = format!("Tool: {raw_name_text}");
        let raw_description = tool
            .get("function")
            .and_then(|f| f.get("description"))
            .filter(|v| *v != &Value::Null)
            .or_else(|| tool.get("description").filter(|v| *v != &Value::Null));
        let description_text = match raw_description {
            Some(value) => text(Some(value)),
            None => fallback.clone(),
        };
        // `String(rawDescription || \`Tool: …\`)`
        let description_source = if description_text.is_empty() {
            fallback.clone()
        } else {
            description_text
        };
        let description = trim_code_points(&description_source, KIRO_TOOL_DESCRIPTION_MAX_LENGTH);

        let schema = tool
            .get("function")
            .and_then(|f| f.get("parameters"))
            .filter(|v| *v != &Value::Null)
            .or_else(|| tool.get("parameters").filter(|v| *v != &Value::Null))
            .or_else(|| tool.get("input_schema").filter(|v| *v != &Value::Null));

        specs.push(json!({
            "toolSpecification": {
                "name": name,
                "description": description,
                "inputSchema": {"json": normalize_root_schema(schema)},
            },
        }));
    }

    NormalizedToolSpecs { specs, name_map }
}

/// `toolCallText(toolUse)`.
fn tool_call_text(tool_use: &Value) -> String {
    let name = match tool_use.get("name").filter(|v| js_truthy(v)) {
        Some(name) => js_number_core::js_string(name),
        None => "unknown".to_string(),
    };
    let input = tool_use
        .get("input")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));
    format!("[Tool call: {name}({})]", text(Some(&input)))
}

/// `toolResultText(toolResult)`.
fn tool_result_text(tool_result: &Value) -> String {
    let content = match tool_result.get("content") {
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|part| {
                let value = part
                    .get("text")
                    .filter(|v| *v != &Value::Null)
                    .unwrap_or(part);
                text(Some(value))
            })
            .filter(|piece| !piece.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        other => text(other),
    };
    let marker = if tool_result.get("status").and_then(Value::as_str) == Some("error") {
        " (error)"
    } else {
        ""
    };
    format!("[Tool result{marker}: {content}]")
}

/// `mergeUser(target, source)`.
fn merge_user(target: &mut Map<String, Value>, source: &Map<String, Value>) {
    append_text(target, &text(source.get("content")));

    let images = source
        .get("images")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty());
    if let Some(images) = images {
        let mut merged = target
            .get("images")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        merged.extend(images.iter().cloned());
        target.insert("images".into(), Value::Array(merged));
    }

    let results = source
        .get("userInputMessageContext")
        .and_then(|c| c.get("toolResults"))
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty());
    if let Some(results) = results {
        let context = target
            .entry("userInputMessageContext")
            .or_insert_with(|| json!({}));
        if let Some(context) = context.as_object_mut() {
            let mut merged = context
                .get("toolResults")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            merged.extend(results.iter().cloned());
            context.insert("toolResults".into(), Value::Array(merged));
        }
    }
}

/// `mergeAssistant(target, source)`.
fn merge_assistant(target: &mut Map<String, Value>, source: &Map<String, Value>) {
    append_text(target, &text(source.get("content")));
    let calls = source
        .get("toolUses")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty());
    if let Some(calls) = calls {
        let mut merged = target
            .get("toolUses")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        merged.extend(calls.iter().cloned());
        target.insert("toolUses".into(), Value::Array(merged));
    }
}

/// `normalizeTurns(history, currentMessage, modelId)`.
fn normalize_turns(
    history: Option<&Value>,
    current_message: Option<&Value>,
    model_id: &Value,
) -> Vec<Value> {
    let mut raw_turns: Vec<Value> = match history {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    if let Some(current) = current_message.filter(|v| js_truthy(v)) {
        raw_turns.push(current.clone());
    }

    let mut turns: Vec<Value> = Vec::new();

    for raw in &raw_turns {
        let is_user = raw.get("userInputMessage").is_some_and(js_truthy);
        let is_assistant = raw.get("assistantResponseMessage").is_some_and(js_truthy);
        // `if (isUser === isAssistant) continue;` — both or neither.
        if is_user == is_assistant {
            continue;
        }

        let turn = if is_user {
            json!({"userInputMessage": js_clone(raw.get("userInputMessage").unwrap_or(&Value::Null))})
        } else {
            json!({"assistantResponseMessage": js_clone(raw.get("assistantResponseMessage").unwrap_or(&Value::Null))})
        };

        let is_user_turn = turn.get("userInputMessage").is_some_and(js_truthy);
        let previous_user = turns
            .last()
            .and_then(|t| t.get("userInputMessage"))
            .is_some_and(js_truthy);
        let previous_assistant = turns
            .last()
            .and_then(|t| t.get("assistantResponseMessage"))
            .is_some_and(js_truthy);

        if is_user_turn && previous_user {
            let source = turn["userInputMessage"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            let last = turns.last_mut().expect("checked above");
            if let Some(target) = last
                .get_mut("userInputMessage")
                .and_then(Value::as_object_mut)
            {
                merge_user(target, &source);
            }
        } else if !is_user_turn && previous_assistant {
            let source = turn["assistantResponseMessage"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            let last = turns.last_mut().expect("checked above");
            if let Some(target) = last
                .get_mut("assistantResponseMessage")
                .and_then(Value::as_object_mut)
            {
                merge_assistant(target, &source);
            }
        } else {
            turns.push(turn);
        }
    }

    if turns
        .first()
        .and_then(|t| t.get("assistantResponseMessage"))
        .is_some_and(js_truthy)
    {
        turns.insert(
            0,
            json!({"userInputMessage": {"content": "continue", "modelId": model_id}}),
        );
    }
    let needs_tail = turns.is_empty()
        || turns
            .last()
            .and_then(|t| t.get("assistantResponseMessage"))
            .is_some_and(js_truthy);
    if needs_tail {
        turns.push(json!({"userInputMessage": {"content": "continue", "modelId": model_id}}));
    }

    for turn in turns.iter_mut() {
        let has_user = turn.get("userInputMessage").is_some_and(js_truthy);
        if has_user {
            let Some(user) = turn
                .get_mut("userInputMessage")
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            let trimmed = js_trim(&text(user.get("content"))).to_string();
            let content = if trimmed.is_empty() {
                let has_results = user
                    .get("userInputMessageContext")
                    .and_then(|c| c.get("toolResults"))
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty());
                kiro_empty_user_content(has_results).to_string()
            } else {
                trimmed
            };
            user.insert("content".into(), Value::String(content));

            // `user.modelId ||= modelId` — only a falsy model takes the default,
            // and an **undefined** default writes nothing at all (`undefined ||=
            // undefined` leaves the key absent rather than storing `null`).
            if !user.get("modelId").is_some_and(js_truthy) && js_truthy(model_id) {
                user.insert("modelId".into(), model_id.clone());
            }
            if user
                .get("userInputMessageContext")
                .and_then(|c| c.get("tools"))
                .is_some_and(js_truthy)
            {
                if let Some(context) = user
                    .get_mut("userInputMessageContext")
                    .and_then(Value::as_object_mut)
                {
                    context.shift_remove("tools");
                }
            }
        } else if let Some(assistant) = turn
            .get_mut("assistantResponseMessage")
            .and_then(Value::as_object_mut)
        {
            let trimmed = js_trim(&text(assistant.get("content"))).to_string();
            assistant.insert(
                "content".into(),
                Value::String(if trimmed.is_empty() {
                    "...".to_string()
                } else {
                    trimmed
                }),
            );
        }
    }

    turns
}

/// `rawId(value)`.
fn raw_id(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `reserveToolId(value, turnIndex, callIndex, name, usedIds)`.
fn reserve_tool_id(
    value: Option<&Value>,
    turn_index: usize,
    call_index: usize,
    name: &Value,
    used_ids: &mut Vec<String>,
) -> String {
    let sanitized: String = raw_id(value)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let name_text = js_number_core::js_string(name);
    let name_part = if name_text.is_empty() {
        "tool"
    } else {
        &name_text
    };
    let generated = format!("call_msg{turn_index}_tc{call_index}_{name_part}");
    let seed = if !sanitized.is_empty() {
        sanitized
    } else {
        generated
    };
    let base = trim_code_points(&seed, KIRO_TOOL_ID_MAX_LENGTH);

    let mut candidate = base.clone();
    let mut suffix = 2;
    while used_ids.contains(&candidate) {
        let tail = format!("_{suffix}");
        suffix += 1;
        let keep = KIRO_TOOL_ID_MAX_LENGTH - tail.chars().count();
        candidate = trim_code_points(&base, keep) + &tail;
    }
    used_ids.push(candidate.clone());
    candidate
}

/// `normalizeToolInput(input)` — `None` is the source's `null` (invalid).
fn normalize_tool_input(input: Option<&Value>) -> Option<Value> {
    match input {
        Some(value) if value.is_object() => Some(js_clone(value)),
        Some(Value::String(text_value)) => match serde_json::from_str::<Value>(text_value) {
            Ok(parsed) if parsed.is_object() => Some(parsed),
            // A parse error returns the source's `null` **immediately**; a
            // successfully parsed non-object falls through to the tail.
            Err(_) => None,
            Ok(_) => None,
        },
        None | Some(Value::Null) => Some(json!({})),
        // Arrays and scalars are invalid, not empty.
        Some(_) => None,
    }
}

/// `normalizeToolResult(result)`.
fn normalize_tool_result(result: &Value) -> Value {
    let content: Vec<Value> = match result.get("content") {
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|part| {
                let value = part
                    .get("text")
                    .filter(|v| *v != &Value::Null)
                    .unwrap_or(part);
                json!({"text": text(Some(value))})
            })
            .collect(),
        other => vec![json!({"text": text(other)})],
    };
    let content = if content.is_empty() {
        vec![json!({"text": ""})]
    } else {
        content
    };
    json!({
        "toolUseId": raw_id(result.get("toolUseId")),
        "status": if result.get("status").and_then(Value::as_str) == Some("error") {
            "error"
        } else {
            "success"
        },
        "content": content,
    })
}

/// `flattenResults(userMessage, results)`.
fn flatten_results(user_message: &mut Map<String, Value>, results: &[Value]) {
    for result in results {
        append_text(user_message, &tool_result_text(result));
    }
}

/// `cleanUserContext(userMessage)`.
fn clean_user_context(user_message: &mut Map<String, Value>) {
    if let Some(context) = user_message
        .get_mut("userInputMessageContext")
        .and_then(Value::as_object_mut)
    {
        if !context
            .get("toolResults")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            context.shift_remove("toolResults");
        }
        if !context
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            context.shift_remove("tools");
        }
        if context.is_empty() {
            user_message.shift_remove("userInputMessageContext");
        }
    }
}

/// Accumulated repair counters.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KiroRepairs {
    pub missing_results: i64,
    pub orphan_results: i64,
    pub invalid_tool_uses: i64,
}

impl KiroRepairs {
    pub fn to_json(&self) -> Value {
        json!({
            "missingResults": self.missing_results,
            "orphanResults": self.orphan_results,
            "invalidToolUses": self.invalid_tool_uses,
        })
    }
}

/// `reconcileToolPair(assistant, user, turnIndex, nameMap, specNames, usedIds, repairs)`.
fn reconcile_tool_pair(
    assistant: &mut Map<String, Value>,
    user: &mut Map<String, Value>,
    turn_index: usize,
    name_map: &[(String, String)],
    spec_names: &[String],
    used_ids: &mut Vec<String>,
    repairs: &mut KiroRepairs,
) {
    let calls: Vec<Value> = assistant
        .get("toolUses")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let results: Vec<Value> = user
        .get("userInputMessageContext")
        .and_then(|c| c.get("toolResults"))
        .and_then(Value::as_array)
        .map(|items| items.iter().map(normalize_tool_result).collect())
        .unwrap_or_default();

    if calls.is_empty() {
        if !results.is_empty() {
            flatten_results(user, &results);
            repairs.orphan_results += results.len() as i64;
        }
        if let Some(context) = user
            .get_mut("userInputMessageContext")
            .and_then(Value::as_object_mut)
        {
            context.shift_remove("toolResults");
        }
        clean_user_context(user);
        return;
    }

    struct Record {
        key: String,
        mapped_name: Value,
        input: Option<Value>,
        call_index: usize,
        result: Option<Value>,
        raw_input: Value,
    }

    // `callQueues` — key → the records in call order.
    let mut queues: Vec<(String, Vec<usize>)> = Vec::new();
    let mut records: Vec<Record> = Vec::new();

    for (call_index, call) in calls.iter().enumerate() {
        let key = raw_id(call.get("toolUseId"));
        let mapped_name = call
            .get("name")
            .and_then(Value::as_str)
            .and_then(|name| {
                name_map
                    .iter()
                    .find(|(source, _)| source == name)
                    .map(|(_, mapped)| Value::String(mapped.clone()))
            })
            .unwrap_or_else(|| call.get("name").cloned().unwrap_or(Value::Null));
        let input = normalize_tool_input(call.get("input"));
        let raw_input = call.get("input").cloned().unwrap_or(Value::Null);

        let slot = records.len();
        records.push(Record {
            key: key.clone(),
            mapped_name,
            input,
            call_index,
            result: None,
            raw_input,
        });
        match queues.iter_mut().find(|(k, _)| *k == key) {
            Some((_, list)) => list.push(slot),
            None => queues.push((key, vec![slot])),
        }
    }

    let mut orphan_results: Vec<Value> = Vec::new();
    for result in &results {
        let key = raw_id(result.get("toolUseId"));
        let candidate = queues
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, list)| {
                list.iter()
                    .copied()
                    .find(|slot| records[*slot].result.is_none())
            });
        match candidate {
            Some(slot) => records[slot].result = Some(result.clone()),
            None => orphan_results.push(result.clone()),
        }
    }

    let mut kept_calls: Vec<Value> = Vec::new();
    let mut kept_results: Vec<Value> = Vec::new();

    for record in &records {
        let has_spec = record
            .mapped_name
            .as_str()
            .is_some_and(|name| spec_names.iter().any(|s| s == name));
        let valid = record.result.is_some() && has_spec && record.input.is_some();
        if !valid {
            let call_text = tool_call_text(&json!({
                "name": record.mapped_name,
                "input": record.raw_input,
            }));
            append_text(assistant, &call_text);
            if record.result.is_none() {
                repairs.missing_results += 1;
            }
            if !(has_spec && record.input.is_some()) {
                repairs.invalid_tool_uses += 1;
            }
            if let Some(result) = &record.result {
                flatten_results(user, std::slice::from_ref(result));
                repairs.orphan_results += 1;
            }
            continue;
        }

        let tool_use_id = reserve_tool_id(
            Some(&Value::String(record.key.clone())),
            turn_index,
            record.call_index,
            &record.mapped_name,
            used_ids,
        );
        kept_calls.push(json!({
            "toolUseId": tool_use_id,
            "name": record.mapped_name,
            "input": record.input.clone().expect("validated"),
        }));
        let mut merged = record.result.clone().expect("validated");
        if let Some(map) = merged.as_object_mut() {
            map.insert("toolUseId".into(), Value::String(tool_use_id));
        }
        kept_results.push(merged);
    }

    if !orphan_results.is_empty() {
        flatten_results(user, &orphan_results);
        repairs.orphan_results += orphan_results.len() as i64;
    }

    if kept_calls.is_empty() {
        assistant.shift_remove("toolUses");
    } else {
        assistant.insert("toolUses".into(), Value::Array(kept_calls));
    }

    user.entry("userInputMessageContext")
        .or_insert_with(|| json!({}));
    if let Some(context) = user
        .get_mut("userInputMessageContext")
        .and_then(Value::as_object_mut)
    {
        if kept_results.is_empty() {
            context.shift_remove("toolResults");
        } else {
            context.insert("toolResults".into(), Value::Array(kept_results));
        }
    }
    clean_user_context(user);
}

/// `validateKiroConversation(history, currentMessage, toolSpecs)` —
/// `{ valid, errors }`.
pub fn validate_kiro_conversation(
    history: Option<&Value>,
    current_message: Option<&Value>,
    tool_specs: &[Value],
) -> Value {
    let mut errors: Vec<Value> = Vec::new();
    let mut turns: Vec<Value> = match history {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    if let Some(current) = current_message.filter(|v| js_truthy(v)) {
        turns.push(current.clone());
    }

    let spec_names: Vec<String> = tool_specs
        .iter()
        .filter_map(|spec| {
            spec.get("toolSpecification")
                .and_then(|t| t.get("name"))
                .filter(|v| js_truthy(v))
                .map(js_number_core::js_string)
        })
        .collect();
    let mut used_ids: Vec<String> = Vec::new();

    for index in 0..turns.len() {
        let expected_user = index % 2 == 0;
        let is_user = turns[index].get("userInputMessage").is_some_and(js_truthy);
        if is_user != expected_user {
            errors.push(json!(format!("role:{index}")));
        }
        if !is_user {
            let calls: Vec<Value> = turns[index]
                .get("assistantResponseMessage")
                .and_then(|a| a.get("toolUses"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let results: Vec<Value> = turns
                .get(index + 1)
                .and_then(|t| t.get("userInputMessage"))
                .and_then(|u| u.get("userInputMessageContext"))
                .and_then(|c| c.get("toolResults"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            let call_ids: Vec<Value> = calls
                .iter()
                .map(|c| c.get("toolUseId").cloned().unwrap_or(Value::Null))
                .collect();
            let result_ids: Vec<Value> = results
                .iter()
                .map(|r| r.get("toolUseId").cloned().unwrap_or(Value::Null))
                .collect();

            let mismatched =
                calls.len() != results.len() || call_ids.iter().any(|id| !result_ids.contains(id));
            if mismatched {
                errors.push(json!(format!("pair:{index}")));
            }
            for call in &calls {
                let id = call.get("toolUseId").cloned().unwrap_or(Value::Null);
                if !js_truthy(&id) || used_ids.contains(&js_number_core::js_string(&id)) {
                    errors.push(json!(format!("id:{index}")));
                }
                used_ids.push(js_number_core::js_string(&id));
                let name = call.get("name").cloned().unwrap_or(Value::Null);
                if !spec_names.contains(&js_number_core::js_string(&name)) {
                    errors.push(json!(format!("spec:{index}")));
                }
            }
        } else if index == 0 {
            let results_empty = turns[index]
                .get("userInputMessage")
                .and_then(|u| u.get("userInputMessageContext"))
                .and_then(|c| c.get("toolResults"))
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if results_empty {
                errors.push(json!("orphan:0"));
            }
        }
    }

    let has_current = current_message
        .and_then(|c| c.get("userInputMessage"))
        .and_then(|u| u.get("content"))
        .is_some_and(js_truthy);
    if !has_current {
        errors.push(json!("current"));
    }

    json!({"valid": errors.is_empty(), "errors": errors})
}

/// `flattenAllStructuredTools(turns, repairs)`.
fn flatten_all_structured_tools(turns: &mut [Value], repairs: &mut KiroRepairs) {
    for turn in turns.iter_mut() {
        let take_calls = turn
            .get("assistantResponseMessage")
            .and_then(|a| a.get("toolUses"))
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        if take_calls {
            let calls = turn
                .get("assistantResponseMessage")
                .and_then(|a| a.get("toolUses"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if let Some(assistant) = turn
                .get_mut("assistantResponseMessage")
                .and_then(Value::as_object_mut)
            {
                for call in &calls {
                    append_text(assistant, &tool_call_text(call));
                }
                repairs.invalid_tool_uses += calls.len() as i64;
                assistant.shift_remove("toolUses");
            }
        }

        let take_results = turn
            .get("userInputMessage")
            .and_then(|u| u.get("userInputMessageContext"))
            .and_then(|c| c.get("toolResults"))
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        if take_results {
            let results = turn
                .get("userInputMessage")
                .and_then(|u| u.get("userInputMessageContext"))
                .and_then(|c| c.get("toolResults"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if let Some(user) = turn
                .get_mut("userInputMessage")
                .and_then(Value::as_object_mut)
            {
                flatten_results(user, &results);
                repairs.orphan_results += results.len() as i64;
                if let Some(context) = user
                    .get_mut("userInputMessageContext")
                    .and_then(Value::as_object_mut)
                {
                    context.shift_remove("toolResults");
                }
                clean_user_context(user);
            }
        }
    }
}

/// The result of [`canonicalize_kiro_conversation`].
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalConversation {
    pub history: Vec<Value>,
    pub current_message: Value,
    pub repairs: KiroRepairs,
    pub valid: bool,
    pub errors: Vec<Value>,
}

/// `canonicalizeKiroConversation({history, currentMessage, modelId, toolSpecs, nameMap})`.
///
/// `name_map` is the caller's `Map` and is not written by this pass (the source
/// only reads it), so it is taken by value.
#[allow(clippy::too_many_arguments)]
pub fn canonicalize_kiro_conversation(
    history: Option<&Value>,
    current_message: Option<&Value>,
    model_id: &Value,
    tool_specs: &[Value],
    name_map: &[(String, String)],
) -> CanonicalConversation {
    let mut turns = normalize_turns(history, current_message, model_id);
    let mut repairs = KiroRepairs::default();
    let spec_names: Vec<String> = tool_specs
        .iter()
        .filter_map(|spec| {
            spec.get("toolSpecification")
                .and_then(|t| t.get("name"))
                .filter(|v| js_truthy(v))
                .map(js_number_core::js_string)
        })
        .collect();
    let mut used_ids: Vec<String> = Vec::new();

    let mut index = 0;
    while index < turns.len() {
        let leading_results = turns
            .get(index)
            .and_then(|t| t.get("userInputMessage"))
            .and_then(|u| u.get("userInputMessageContext"))
            .and_then(|c| c.get("toolResults"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        if index == 0 && !leading_results.is_empty() {
            if let Some(user) = turns[index]
                .get_mut("userInputMessage")
                .and_then(Value::as_object_mut)
            {
                flatten_results(user, &leading_results);
                repairs.orphan_results += leading_results.len() as i64;
                if let Some(context) = user
                    .get_mut("userInputMessageContext")
                    .and_then(Value::as_object_mut)
                {
                    context.shift_remove("toolResults");
                }
                clean_user_context(user);
            }
        }

        let has_assistant = turns
            .get(index + 1)
            .and_then(|t| t.get("assistantResponseMessage"))
            .is_some_and(js_truthy);
        let has_next_user = turns
            .get(index + 2)
            .and_then(|t| t.get("userInputMessage"))
            .is_some_and(js_truthy);

        if has_assistant && has_next_user {
            // Two disjoint mutable borrows: the assistant turn and the user turn
            // two slots later.
            let (head, tail) = turns.split_at_mut(index + 2);
            let assistant_turn = &mut head[index + 1];
            let user_turn = &mut tail[0];
            if let (Some(assistant), Some(user)) = (
                assistant_turn
                    .get_mut("assistantResponseMessage")
                    .and_then(Value::as_object_mut),
                user_turn
                    .get_mut("userInputMessage")
                    .and_then(Value::as_object_mut),
            ) {
                reconcile_tool_pair(
                    assistant,
                    user,
                    index + 1,
                    name_map,
                    &spec_names,
                    &mut used_ids,
                    &mut repairs,
                );
            }
        }

        index += 2;
    }

    let current_index = turns.len() - 1;
    if let Some(user) = turns[current_index]
        .get_mut("userInputMessage")
        .and_then(Value::as_object_mut)
    {
        user.entry("userInputMessageContext")
            .or_insert_with(|| json!({}));
        if !tool_specs.is_empty() {
            if let Some(context) = user
                .get_mut("userInputMessageContext")
                .and_then(Value::as_object_mut)
            {
                context.insert("tools".into(), js_clone(&Value::Array(tool_specs.to_vec())));
            }
        }
    }
    if let Some(user) = turns[current_index]
        .get_mut("userInputMessage")
        .and_then(Value::as_object_mut)
    {
        clean_user_context(user);
    }
    let final_current = turns[current_index].clone();

    let mut final_history: Vec<Value> = turns[..turns.len() - 1].to_vec();
    let validation = validate_kiro_conversation(
        Some(&Value::Array(final_history.clone())),
        Some(&final_current),
        tool_specs,
    );

    if validation["valid"] == json!(false) {
        flatten_all_structured_tools(&mut turns, &mut repairs);
        final_history = turns[..turns.len() - 1].to_vec();
        let revalidated = validate_kiro_conversation(
            Some(&Value::Array(final_history.clone())),
            Some(&final_current),
            tool_specs,
        );
        return CanonicalConversation {
            history: final_history,
            current_message: final_current,
            repairs,
            valid: revalidated["valid"] == json!(true),
            errors: revalidated["errors"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        };
    }

    CanonicalConversation {
        history: final_history,
        current_message: final_current,
        repairs,
        valid: true,
        errors: Vec::new(),
    }
}

fn js_truthy(v: &Value) -> bool {
    match v {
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

    fn canonical(history: Value, current: Value) -> CanonicalConversation {
        canonicalize_kiro_conversation(Some(&history), Some(&current), &json!("m1"), &[], &[])
    }

    #[test]
    fn an_empty_conversation_gets_one_continue_turn() {
        let out = canonical(json!([]), Value::Null);
        assert_eq!(out.history.len(), 0);
        assert_eq!(
            out.current_message["userInputMessage"]["content"],
            json!("continue")
        );
        assert_eq!(
            out.current_message["userInputMessage"]["modelId"],
            json!("m1")
        );
        assert!(out.valid);
    }

    #[test]
    fn a_leading_assistant_turn_gets_a_continue_opener() {
        let out = canonical(
            json!([{"assistantResponseMessage": {"content": "early"}}]),
            json!({"userInputMessage": {"content": "c"}}),
        );
        assert_eq!(
            out.history[0]["userInputMessage"]["content"],
            json!("continue")
        );
        assert_eq!(
            out.history[1]["assistantResponseMessage"]["content"],
            json!("early")
        );
    }

    #[test]
    fn adjacent_same_role_turns_merge_content_and_tools_are_dropped() {
        let out = canonical(
            json!([
                {"userInputMessage": {"content": "u1"}},
                {"userInputMessage": {"content": "u2", "userInputMessageContext": {"tools": [{"t": 1}]}}},
            ]),
            json!({"userInputMessage": {"content": "c"}}),
        );
        // All three user turns merge into the single current message, so the
        // history is empty and the `tools` key is stripped on the way.
        assert!(out.history.is_empty());
        assert_eq!(
            out.current_message["userInputMessage"]["content"],
            json!("u1\n\nu2\n\nc")
        );
        assert!(out.current_message["userInputMessage"]
            .get("userInputMessageContext")
            .is_none());
    }

    #[test]
    fn a_turn_carrying_both_keys_is_dropped() {
        let out = canonical(
            json!([{"userInputMessage": {"content": "a"}, "assistantResponseMessage": {"content": "b"}}]),
            json!({"userInputMessage": {"content": "c"}}),
        );
        assert_eq!(out.history.len(), 0);
    }

    #[test]
    fn empty_user_content_uses_the_tool_results_placeholder() {
        let out = canonical(
            json!([]),
            json!({"userInputMessage": {"content": "  ", "userInputMessageContext": {
                "toolResults": [{"toolUseId": "t1", "content": "x"}]}}}),
        );
        // The leading tool result is flattened onto the user turn after the
        // placeholder is chosen, so both appear.
        assert_eq!(
            out.current_message["userInputMessage"]["content"],
            json!(format!(
                "{KIRO_TOOL_RESULTS_PLACEHOLDER}\n\n[Tool result: x]"
            ))
        );
    }

    #[test]
    fn an_empty_assistant_turn_becomes_an_ellipsis() {
        let out = canonical(
            json!([
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"content": "   "}},
            ]),
            json!({"userInputMessage": {"content": "c"}}),
        );
        assert_eq!(
            out.history[1]["assistantResponseMessage"]["content"],
            json!("...")
        );
    }

    #[test]
    fn a_valid_pair_survives_with_a_reserved_id() {
        let specs = vec![json!({"toolSpecification": {"name": "read"}})];
        let out = canonicalize_kiro_conversation(
            Some(&json!([
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"toolUses": [
                    {"toolUseId": "same id!", "name": "read", "input": {"p": 1}},
                ]}},
                {"userInputMessage": {"userInputMessageContext": {"toolResults": [
                    {"toolUseId": "same id!", "content": "ok"},
                ]}}},
            ])),
            Some(&json!({"userInputMessage": {"content": "c"}})),
            &json!("m1"),
            &specs,
            &[],
        );
        // The assistant turn had no `content`, so the call flattener appended
        // nothing and the key is absent — only the call text would have added it.
        assert_eq!(
            out.history[1]["assistantResponseMessage"]["content"],
            json!("...")
        );
        let call = &out.history[1]["assistantResponseMessage"]["toolUses"][0];
        // The sanitizer strips the space and the `!`.
        assert_eq!(call["toolUseId"], json!("sameid"));
        assert_eq!(call["input"], json!({"p": 1}));
        // The bare tool-result user turn is the last turn, so it becomes the
        // current message rather than part of the history.
        assert_eq!(
            out.current_message["userInputMessage"]["userInputMessageContext"]["toolResults"][0]
                ["toolUseId"],
            json!("sameid")
        );
        assert_eq!(out.repairs, KiroRepairs::default());
        assert!(out.valid);
    }

    #[test]
    fn a_duplicate_id_gets_a_suffix() {
        let specs = vec![json!({"toolSpecification": {"name": "read"}})];
        let out = canonicalize_kiro_conversation(
            Some(&json!([
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"toolUses": [
                    {"toolUseId": "dup", "name": "read", "input": {}},
                    {"toolUseId": "dup", "name": "read", "input": {}},
                ]}},
                {"userInputMessage": {"userInputMessageContext": {"toolResults": [
                    {"toolUseId": "dup", "content": "1"},
                    {"toolUseId": "dup", "content": "2"},
                ]}}},
            ])),
            Some(&json!({"userInputMessage": {"content": "c"}})),
            &json!("m1"),
            &specs,
            &[],
        );
        let calls = out.history[1]["assistantResponseMessage"]["toolUses"]
            .as_array()
            .expect("calls");
        assert_eq!(calls[0]["toolUseId"], json!("dup"));
        assert_eq!(calls[1]["toolUseId"], json!("dup_2"));
    }

    #[test]
    fn a_missing_result_flattens_the_call_into_assistant_text() {
        let specs = vec![json!({"toolSpecification": {"name": "read"}})];
        let out = canonicalize_kiro_conversation(
            Some(&json!([
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"content": "", "toolUses": [
                    {"toolUseId": "t1", "name": "read", "input": {"p": "/a"}},
                ]}},
                {"userInputMessage": {"content": "hi"}},
            ])),
            Some(&json!({"userInputMessage": {"content": "c"}})),
            &json!("m1"),
            &specs,
            &[],
        );
        assert_eq!(out.repairs.missing_results, 1);
        assert!(out.history[1]["assistantResponseMessage"]["content"]
            .as_str()
            .unwrap()
            .contains("[Tool call: read({\"p\":\"/a\"})]"));
    }

    #[test]
    fn an_orphan_result_flattens_into_user_text() {
        let out = canonical(
            json!([
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"content": "a"}},
                {"userInputMessage": {"content": "", "userInputMessageContext": {
                    "toolResults": [{"toolUseId": "x", "status": "error", "content": "boom"}]}}},
            ]),
            json!({"userInputMessage": {"content": "c"}}),
        );
        assert_eq!(out.repairs.orphan_results, 1);
        // The trailing empty user turn and the current message merge, so the
        // flattened result lands on `currentMessage`.
        assert_eq!(
            out.current_message["userInputMessage"]["content"],
            json!("c\n\n[Tool result (error): boom]")
        );
    }

    #[test]
    fn a_call_without_a_spec_is_invalid_and_flattened() {
        let out = canonical(
            json!([
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"toolUses": [
                    {"toolUseId": "t1", "name": "unknown", "input": {}},
                ]}},
                {"userInputMessage": {"userInputMessageContext": {"toolResults": [
                    {"toolUseId": "t1", "content": "r"},
                ]}}},
            ]),
            json!({"userInputMessage": {"content": "c"}}),
        );
        assert_eq!(out.repairs.invalid_tool_uses, 1);
        assert!(out.history[1]["assistantResponseMessage"]
            .get("toolUses")
            .is_none());
    }

    #[test]
    fn a_non_object_tool_input_is_invalid() {
        let specs = vec![json!({"toolSpecification": {"name": "read"}})];
        let out = canonicalize_kiro_conversation(
            Some(&json!([
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"toolUses": [
                    {"toolUseId": "t1", "name": "read", "input": [1, 2]},
                ]}},
                {"userInputMessage": {"userInputMessageContext": {"toolResults": [
                    {"toolUseId": "t1", "content": "r"},
                ]}}},
            ])),
            Some(&json!({"userInputMessage": {"content": "c"}})),
            &json!("m1"),
            &specs,
            &[],
        );
        assert!(out.repairs.invalid_tool_uses >= 1);
    }

    #[test]
    fn a_json_string_tool_input_is_parsed() {
        let specs = vec![json!({"toolSpecification": {"name": "read"}})];
        let out = canonicalize_kiro_conversation(
            Some(&json!([
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"toolUses": [
                    {"toolUseId": "t1", "name": "read", "input": "{\"a\":1}"},
                ]}},
                {"userInputMessage": {"userInputMessageContext": {"toolResults": [
                    {"toolUseId": "t1", "content": "r"},
                ]}}},
            ])),
            Some(&json!({"userInputMessage": {"content": "c"}})),
            &json!("m1"),
            &specs,
            &[],
        );
        assert_eq!(
            out.history[1]["assistantResponseMessage"]["toolUses"][0]["input"],
            json!({"a": 1})
        );
        assert_eq!(out.repairs, KiroRepairs::default());
    }

    #[test]
    fn tool_specs_land_only_on_the_current_message() {
        let specs = vec![json!({"toolSpecification": {"name": "read"}})];
        let out = canonicalize_kiro_conversation(
            Some(&json!([
                {"userInputMessage": {"content": "q", "userInputMessageContext": {"tools": [{"old": 1}]}}},
                {"assistantResponseMessage": {"content": "a"}},
            ])),
            Some(&json!({"userInputMessage": {"content": "c"}})),
            &json!("m1"),
            &specs,
            &[],
        );
        // The `tools` key is stripped, but `cleanUserContext` leaves the
        // (now empty) context object in place rather than deleting it.
        assert_eq!(
            out.history[0]["userInputMessage"]["userInputMessageContext"],
            json!({})
        );
        assert_eq!(
            out.current_message["userInputMessage"]["userInputMessageContext"]["tools"],
            json!(specs)
        );
    }

    #[test]
    fn tool_specs_are_renamed_and_deduplicated() {
        let out = normalize_kiro_tool_specs(Some(&json!([
            {"function": {"name": "read file"}},
            {"function": {"name": "read file", "description": "dup"}},
            {"function": {"name": "read?file"}},
            {"name": "__x__"},
            {"function": {"name": "   "}},
        ])));
        let names: Vec<&str> = out
            .specs
            .iter()
            .map(|s| s["toolSpecification"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["read_file", "read_file_2", "x"]);
        assert_eq!(out.name_map.len(), 3);
    }

    #[test]
    fn the_root_schema_is_forced_to_an_object() {
        let out = normalize_kiro_tool_specs(Some(&json!([
            {"name": "t", "parameters": {
                "type": "string",
                "additionalProperties": false,
                "properties": {"a": {"type": "x", "additionalProperties": true}},
                "required": ["a", "missing"],
            }},
        ])));
        let schema = &out.specs[0]["toolSpecification"]["inputSchema"]["json"];
        assert_eq!(schema["type"], json!("object"));
        assert!(schema.get("additionalProperties").is_none());
        assert_eq!(schema["required"], json!(["a"]));
        assert!(schema["properties"]["a"]
            .get("additionalProperties")
            .is_none());
    }

    #[test]
    fn a_schema_with_no_properties_gets_an_empty_object() {
        let out = normalize_kiro_tool_specs(Some(&json!([{"name": "t"}])));
        let schema = &out.specs[0]["toolSpecification"]["inputSchema"]["json"];
        assert_eq!(schema["properties"], json!({}));
        assert!(schema.get("required").is_none());
    }

    #[test]
    fn validation_reports_role_pair_and_spec_errors() {
        let specs = vec![json!({"toolSpecification": {"name": "read"}})];
        let out = validate_kiro_conversation(
            Some(&json!([
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"toolUses": [
                    {"toolUseId": "a", "name": "unknown"},
                ]}},
                {"assistantResponseMessage": {"content": "wrong role"}},
            ])),
            Some(&json!({"userInputMessage": {"content": "c"}})),
            &specs,
        );
        assert_eq!(out["valid"], json!(false));
        let errors: Vec<&str> = out["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e.as_str().unwrap())
            .collect();
        assert!(errors.contains(&"role:2"));
        assert!(errors.contains(&"pair:1"));
        assert!(errors.contains(&"spec:1"));
    }

    #[test]
    fn a_missing_current_content_is_a_validation_error() {
        // `[...(history || []), currentMessage].filter(Boolean)` keeps the
        // current turn in `turns` but a `history` of `null` contributes nothing
        // — so index 0 is the current *user* turn and no `role:0` is reported.
        let out = validate_kiro_conversation(
            None,
            Some(&json!({"userInputMessage": {"content": ""}})),
            &[],
        );
        assert_eq!(out["errors"], json!(["current"]));
    }

    #[test]
    fn the_fallback_flattens_everything_when_validation_fails() {
        // A trailing assistant turn with tool calls has no following user turn
        // to pair against, so the canonicalizer appends "continue"; here the
        // interesting part is that the fallback runs and the result is valid.
        let specs = vec![json!({"toolSpecification": {"name": "read"}})];
        let out = canonicalize_kiro_conversation(
            Some(&json!([
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"toolUses": [
                    {"toolUseId": "t1", "name": "read", "input": {}},
                ]}},
            ])),
            Some(&json!({"userInputMessage": {"content": ""}})),
            &json!("m1"),
            &specs,
            &[],
        );
        assert!(out.valid, "errors: {:?}", out.errors);
        assert_eq!(
            out.current_message["userInputMessage"]["content"],
            json!("continue")
        );
    }
}
