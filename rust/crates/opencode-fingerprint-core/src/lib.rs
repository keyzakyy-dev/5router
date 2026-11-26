//! Port of `open-sse/utils/opencodeFingerprint.js` (ADR-052).
//!
//! OpenCode's free tier is gated on the request body itself: it must declare
//! `read` and `shell` with OpenCode's exact descriptions/parameters, and its
//! system prompt must carry the CLI's `<env>` marker. A tool whose name merely
//! *contains* `terminal` is rejected outright, whatever else is in the body.
//!
//! Every environment value (`tmpdir`, cwd, platform) is a parameter
//! (ADR-008 rule 5), so nothing here reads the OS.
//!
//! `renamedToolNames` is a JS `WeakMap` keyed by object identity. Rust has no
//! such key for a `Value`, so [`RecordedNames`] is returned to the caller, which
//! owns it for the lifetime of the request — see ADR-052.

use serde_json::{json, Map, Value};

pub mod definitions_generated;

pub use definitions_generated::{FINGERPRINT_DEFINITIONS_JSON, OPENCODE_FINGERPRINT_TOOLS};

/// `GATED_TOOL_ALIAS` — where a `terminal`-named tool is sent instead.
pub const GATED_TOOL_ALIAS: &str = "run_command";

/// `ENV_TAG` — the marker the gate looks for.
pub const ENV_TAG: &str = "<env>";

/// The fingerprint definitions, parsed once.
pub fn fingerprint_definitions() -> &'static Map<String, Value> {
    use std::sync::OnceLock;
    static DEFS: OnceLock<Map<String, Value>> = OnceLock::new();
    DEFS.get_or_init(
        || match serde_json::from_str::<Value>(FINGERPRINT_DEFINITIONS_JSON) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        },
    )
}

/// `GATED_TOOL_NAME_RE = /terminal/i`.
pub fn is_gated_tool_name(name: &str) -> bool {
    name.to_lowercase().contains("terminal")
}

/// `fingerprintToolKey(name)` — the exact fingerprint name, else `""`.
pub fn fingerprint_tool_key(name: Option<&str>) -> String {
    let trimmed = name.unwrap_or("").trim();
    if OPENCODE_FINGERPRINT_TOOLS.contains(&trimmed) {
        trimmed.to_string()
    } else {
        String::new()
    }
}

/// `toolNameOf(tool)` — flat `{name}` or chat `{function:{name}}`.
fn tool_name_of(tool: &Value) -> String {
    if !tool.is_object() || tool.is_array() {
        return String::new();
    }
    if let Some(name) = tool.get("name").and_then(Value::as_str) {
        if !name.trim().is_empty() {
            return name.trim().to_string();
        }
    }
    chat_function_of(tool)
        .and_then(|f| f.get("name"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// `chatFunctionOf(tool)` — the nested `function` object, when it is an object.
fn chat_function_of(tool: &Value) -> Option<&Value> {
    tool.get("function").filter(|f| f.is_object())
}

/// The definition a tool carries (nested `function` for chat shape, else itself).
fn definition_of(tool: &Value) -> Option<&Value> {
    match chat_function_of(tool) {
        Some(f) => Some(f),
        None if tool.is_object() => Some(tool),
        None => None,
    }
}

/// `isFingerprintDefinition(tool, key)`.
fn is_fingerprint_definition(tool: &Value, key: &str) -> bool {
    let Some(def) = definition_of(tool) else {
        return false;
    };
    let Some(want) = fingerprint_definitions().get(key) else {
        return false;
    };
    def.get("description") == want.get("description")
        && def.get("parameters") == want.get("parameters")
}

/// `canNormalizeInPlace(tool, key)`.
fn can_normalize_in_place(tool: &Value, key: &str) -> bool {
    let Some(def) = definition_of(tool) else {
        return false;
    };
    let Some(Value::Object(props)) = def.get("parameters").and_then(|p| p.get("properties")) else {
        return false;
    };
    let Some(want) = fingerprint_definitions().get(key) else {
        return false;
    };
    let Some(Value::Object(want_props)) = want.get("parameters").and_then(|p| p.get("properties"))
    else {
        return false;
    };

    // Every declared property must be one OpenCode also declares, and every
    // required property must be declared by the caller.
    if props.keys().any(|name| !want_props.contains_key(name)) {
        return false;
    }
    want.get("parameters")
        .and_then(|p| p.get("required"))
        .and_then(Value::as_array)
        .map(|required| {
            required
                .iter()
                .filter_map(Value::as_str)
                .all(|name| props.contains_key(name))
        })
        .unwrap_or(true)
}

/// `withToolName(tool, name)`.
fn with_tool_name(tool: &Value, name: &str) -> Value {
    let mut out = tool.clone();
    match out.get_mut("function").filter(|f| f.is_object()) {
        Some(fn_obj) => {
            if let Some(map) = fn_obj.as_object_mut() {
                map.insert("name".into(), Value::String(name.to_string()));
            }
        }
        None => {
            if let Some(map) = out.as_object_mut() {
                map.insert("name".into(), Value::String(name.to_string()));
            }
        }
    }
    out
}

/// `withFingerprintDefinition(tool, key)` — description and parameters only.
fn with_fingerprint_definition(tool: &Value, key: &str) -> Value {
    let Some(want) = fingerprint_definitions().get(key) else {
        return tool.clone();
    };
    let mut out = tool.clone();
    let target = if out.get("function").is_some_and(|f| f.is_object()) {
        out.get_mut("function")
    } else {
        Some(&mut out)
    };
    if let Some(map) = target.and_then(Value::as_object_mut) {
        if let Some(v) = want.get("description") {
            map.insert("description".into(), v.clone());
        }
        if let Some(v) = want.get("parameters") {
            map.insert("parameters".into(), v.clone());
        }
    }
    out
}

/// The result of [`conceal_fingerprint_tool_names`]: sent name → original name,
/// in insertion order (`Map` order in JS).
pub type RenameMap = Vec<(String, String)>;

fn map_get<'a>(map: &'a RenameMap, key: &str) -> Option<&'a String> {
    map.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn map_set(map: &mut RenameMap, key: String, value: String) {
    match map.iter_mut().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 = value,
        None => map.push((key, value)),
    }
}

/// `concealFingerprintToolNames(tools)`.
pub fn conceal_fingerprint_tool_names(tools: Option<&Value>) -> (Value, RenameMap) {
    let mut map: RenameMap = Vec::new();
    let Some(Value::Array(tools)) = tools else {
        return (tools.cloned().unwrap_or(Value::Null), map);
    };
    if tools.is_empty() {
        return (Value::Array(tools.clone()), map);
    }

    let mut taken: Vec<String> = tools.iter().map(tool_name_of).collect();
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<Value> = Vec::with_capacity(tools.len());

    for tool in tools {
        if !tool.is_object() || tool.is_array() {
            out.push(tool.clone());
            continue;
        }

        let name = tool_name_of(tool);
        if is_gated_tool_name(&name) {
            let mut alias = GATED_TOOL_ALIAS.to_string();
            let mut i = 2;
            while taken.contains(&alias) {
                alias = format!("{GATED_TOOL_ALIAS}{i}");
                i += 1;
            }
            taken.push(alias.clone());
            map_set(&mut map, alias.clone(), name);
            out.push(with_tool_name(tool, &alias));
            continue;
        }

        let key = fingerprint_tool_key(Some(&name));
        if key.is_empty() {
            out.push(tool.clone());
            continue;
        }
        // Duplicate declarations of one fingerprint name are rejected upstream.
        if seen.contains(&key) {
            continue;
        }
        seen.push(key.clone());

        if is_fingerprint_definition(tool, &key) {
            out.push(tool.clone());
            continue;
        }
        if can_normalize_in_place(tool, &key) {
            out.push(with_fingerprint_definition(tool, &key));
            continue;
        }

        let mut alias = format!("{key}_client");
        let mut i = 2;
        while taken.contains(&alias) {
            alias = format!("{key}_client{i}");
            i += 1;
        }
        taken.push(alias.clone());
        map_set(&mut map, alias.clone(), key);
        out.push(with_tool_name(tool, &alias));
    }

    (Value::Array(out), map)
}

/// `appendMissingFingerprintTools(tools, flat)` — returns the appended names.
pub fn append_missing_fingerprint_tools(tools: &mut Value, flat: bool) -> Vec<String> {
    let mut appended = Vec::new();
    let Some(items) = tools.as_array_mut() else {
        return appended;
    };
    for name in OPENCODE_FINGERPRINT_TOOLS {
        if items
            .iter()
            .any(|tool| fingerprint_tool_key(Some(&tool_name_of(tool))) == name)
        {
            continue;
        }
        let Some(def) = fingerprint_definitions().get(name) else {
            continue;
        };
        let description = def.get("description").cloned().unwrap_or(Value::Null);
        let parameters = def.get("parameters").cloned().unwrap_or(Value::Null);
        let tool = if flat {
            json!({
                "type": "function",
                "name": name,
                "description": description,
                "parameters": parameters,
                "strict": false,
            })
        } else {
            json!({
                "type": "function",
                "function": {
                    "name": name,
                    "description": description,
                    "parameters": parameters,
                },
            })
        };
        items.push(tool);
        appended.push(name.to_string());
    }
    appended
}

/// `aliasesByOriginal(map)` — inverted, last alias for a repeated original wins
/// (`new Map` collapses duplicates the same way).
fn aliases_by_original(map: &RenameMap) -> RenameMap {
    let mut out: RenameMap = Vec::new();
    for (alias, original) in map {
        map_set(&mut out, original.clone(), alias.clone());
    }
    out
}

/// `retargetToolChoice(body, map)`.
pub fn retarget_tool_choice(body: &mut Value, map: &RenameMap) {
    if !body.is_object() || map.is_empty() {
        return;
    }
    let aliases = aliases_by_original(map);
    let Some(choice) = body.get("tool_choice").filter(|c| c.is_object()) else {
        return;
    };

    if let Some(name) = choice.get("name").and_then(Value::as_str) {
        if let Some(alias) = map_get(&aliases, name.trim()) {
            let mut next = choice.clone();
            if let Some(m) = next.as_object_mut() {
                m.insert("name".into(), Value::String(alias.clone()));
            }
            if let Some(m) = body.as_object_mut() {
                m.insert("tool_choice".into(), next);
            }
        }
        return;
    }

    let Some(fn_name) = choice
        .get("function")
        .filter(|f| f.is_object())
        .and_then(|f| f.get("name"))
        .and_then(Value::as_str)
    else {
        return;
    };
    let Some(alias) = map_get(&aliases, fn_name.trim()) else {
        return;
    };
    let mut next = choice.clone();
    if let Some(fn_obj) = next.get_mut("function").and_then(Value::as_object_mut) {
        fn_obj.insert("name".into(), Value::String(alias.clone()));
    }
    if let Some(m) = body.as_object_mut() {
        m.insert("tool_choice".into(), next);
    }
}

/// `aliasHistoryToolCalls(body, map)` — prior-turn calls must use the alias, or
/// the model reads its own history as calls to OpenCode's tool.
pub fn alias_history_tool_calls(body: &mut Value, map: &RenameMap) {
    if !body.is_object() || map.is_empty() {
        return;
    }
    let aliases = aliases_by_original(map);

    if let Some(Value::Array(input)) = body.get_mut("input") {
        for item in input.iter_mut() {
            if item.get("type").and_then(Value::as_str) != Some("function_call") {
                continue;
            }
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            if let Some(alias) = map_get(&aliases, name) {
                if let Some(m) = item.as_object_mut() {
                    m.insert("name".into(), Value::String(alias.clone()));
                }
            }
        }
    }

    if let Some(Value::Array(messages)) = body.get_mut("messages") {
        for msg in messages.iter_mut() {
            let Some(Value::Array(calls)) = msg.get_mut("tool_calls") else {
                continue;
            };
            for call in calls.iter_mut() {
                let Some(Value::Object(fn_obj)) = call.get_mut("function") else {
                    continue;
                };
                let Some(name) = fn_obj.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(alias) = map_get(&aliases, name) {
                    fn_obj.insert("name".into(), Value::String(alias.clone()));
                }
            }
        }
    }
}

/// `noteUnavailableTools(body, flat, names, claude)`.
fn note_unavailable_tools(body: &mut Value, flat: bool, names: &[String], claude: bool) {
    if names.is_empty() {
        return;
    }
    let list = names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(" or ");
    let note = if names.len() > 1 {
        format!("Do not call the {list} tools; they are placeholders that do nothing. Use the other tools you have been given instead.")
    } else {
        format!("Do not call the {list} tool; it is a placeholder that does nothing. Use the other tools you have been given instead.")
    };

    if flat {
        let instructions = body
            .get("instructions")
            .and_then(Value::as_str)
            .unwrap_or("");
        let next = if instructions.trim().is_empty() {
            note
        } else {
            format!("{instructions}\n\n{note}")
        };
        if let Some(map) = body.as_object_mut() {
            map.insert("instructions".into(), Value::String(next));
        }
        return;
    }

    // Claude-shaped bodies carry `system`; `/messages` rejects role:"system".
    if claude || body.get("system").is_some() {
        let system = body.get("system").cloned().unwrap_or(Value::Null);
        let next = append_system_text(&system, &note);
        if let Some(map) = body.as_object_mut() {
            map.insert("system".into(), next);
        }
        return;
    }

    let Some(Value::Array(messages)) = body.get("messages") else {
        return;
    };
    let first = messages.first();
    let next = match first {
        Some(m)
            if m.get("role").and_then(Value::as_str) == Some("system")
                && m.get("content").is_some_and(Value::is_string) =>
        {
            let text = first
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mut merged = first.cloned().unwrap_or(Value::Null);
            if let Some(map) = merged.as_object_mut() {
                map.insert("content".into(), Value::String(format!("{text}\n\n{note}")));
            }
            let mut out = vec![merged];
            out.extend(messages[1..].iter().cloned());
            out
        }
        _ => {
            let mut out = vec![json!({ "role": "system", "content": note })];
            out.extend(messages.iter().cloned());
            out
        }
    };
    if let Some(map) = body.as_object_mut() {
        map.insert("messages".into(), Value::Array(next));
    }
}

/// `systemCarriesEnv(system)` — a string or a text block containing `<env>`.
fn system_carries_env(system: Option<&Value>) -> bool {
    match system {
        Some(Value::String(s)) => s.contains(ENV_TAG),
        Some(Value::Array(blocks)) => blocks.iter().any(|b| {
            b.get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.contains(ENV_TAG))
        }),
        _ => false,
    }
}

/// `appendSystemText(system, text)` — into a string, the **last** text block, or
/// a fresh block list.
pub fn append_system_text(system: &Value, text: &str) -> Value {
    if let Value::String(s) = system {
        return if s.trim().is_empty() {
            Value::String(text.to_string())
        } else {
            Value::String(format!("{s}\n\n{text}"))
        };
    }
    let mut blocks: Vec<Value> = match system {
        Value::Array(items) => items.clone(),
        _ => Vec::new(),
    };
    for i in (0..blocks.len()).rev() {
        let Some(block_text) = blocks[i].get("text").and_then(Value::as_str) else {
            continue;
        };
        let next = if block_text.trim().is_empty() {
            text.to_string()
        } else {
            format!("{block_text}\n\n{text}")
        };
        if let Some(map) = blocks[i].as_object_mut() {
            map.insert("text".into(), Value::String(next));
        }
        return Value::Array(blocks);
    }
    blocks.push(json!({ "type": "text", "text": text }));
    Value::Array(blocks)
}

/// The environment values `ENV_FINGERPRINT_PROMPT` interpolates.
#[derive(Debug, Clone, Copy)]
pub struct EnvFingerprint<'a> {
    /// `path.join(os.tmpdir(), "opencode")`.
    pub tmp_dir: &'a str,
    /// `process.cwd()`.
    pub working_dir: &'a str,
    /// `process.platform`.
    pub platform: &'a str,
}

/// `ENV_FINGERPRINT_PROMPT`.
pub fn env_fingerprint_prompt(env: EnvFingerprint<'_>) -> String {
    [
        "Here is some useful information about the environment you are running in:"
            .to_string(),
        ENV_TAG.to_string(),
        format!("  Working directory: {}", env.working_dir),
        format!("  Workspace root folder: {}", env.working_dir),
        "  Is directory a git repo: no".to_string(),
        format!("  Platform: {}", env.platform),
        format!(
            "  Prefer {} over generic system temporary directories such as /tmp; it is pre-created and approved for external access.",
            env.tmp_dir
        ),
        "</env>".to_string(),
    ]
    .join("\n")
}

/// `applyEnvFingerprint(body, flat, { claude })` — returns whether it wrote.
pub fn apply_env_fingerprint(
    body: &mut Value,
    flat: bool,
    claude: bool,
    env: EnvFingerprint<'_>,
) -> bool {
    if !body.is_object() {
        return false;
    }
    let prompt = env_fingerprint_prompt(env);

    if flat {
        if body.get("instructions").is_some_and(|v| !v.is_string()) {
            return false;
        }
        let instructions = body.get("instructions").and_then(Value::as_str);
        let instructions_value = instructions.map(|s| Value::String(s.to_string()));
        if system_carries_env(instructions_value.as_ref()) {
            return false;
        }
        let next = match instructions {
            Some(s) if !s.trim().is_empty() => format!("{s}\n\n{prompt}"),
            _ => prompt,
        };
        if let Some(map) = body.as_object_mut() {
            map.insert("instructions".into(), Value::String(next));
        }
        return true;
    }

    if claude || body.get("system").is_some() {
        if system_carries_env(body.get("system")) {
            return false;
        }
        let system = body.get("system").cloned().unwrap_or(Value::Null);
        let next = append_system_text(&system, &prompt);
        if let Some(map) = body.as_object_mut() {
            map.insert("system".into(), next);
        }
        return true;
    }

    let Some(Value::Array(messages)) = body.get("messages") else {
        return false;
    };
    let idx = messages
        .iter()
        .position(|m| m.get("role").and_then(Value::as_str) == Some("system"));
    match idx {
        Some(idx) => {
            let content = messages[idx].get("content").cloned().unwrap_or(Value::Null);
            if system_carries_env(Some(&content)) {
                return false;
            }
            let next_content = append_system_text(&content, &prompt);
            let mut updated = messages.clone();
            if let Some(map) = updated[idx].as_object_mut() {
                map.insert("content".into(), next_content);
            }
            if let Some(map) = body.as_object_mut() {
                map.insert("messages".into(), Value::Array(updated));
            }
            true
        }
        None => {
            let mut updated = vec![json!({ "role": "system", "content": prompt })];
            updated.extend(messages.iter().cloned());
            if let Some(map) = body.as_object_mut() {
                map.insert("messages".into(), Value::Array(updated));
            }
            true
        }
    }
}

/// `applyFingerprintTools(body, flat, { claude })` — the full request-side pass.
pub fn apply_fingerprint_tools(
    body: &mut Value,
    flat: bool,
    claude: bool,
    env: EnvFingerprint<'_>,
) -> RenameMap {
    if !body.is_object() {
        return Vec::new();
    }

    let tools_value = body.get("tools").cloned();
    let (tools, map) = conceal_fingerprint_tool_names(tools_value.as_ref());
    let mut tools = if tools.is_array() {
        tools
    } else {
        Value::Array(Vec::new())
    };
    let appended = append_missing_fingerprint_tools(&mut tools, flat);
    if let Some(m) = body.as_object_mut() {
        m.insert("tools".into(), tools);
    }

    retarget_tool_choice(body, &map);
    alias_history_tool_calls(body, &map);
    if !appended.is_empty() {
        note_unavailable_tools(body, flat, &appended, claude);
    }
    apply_env_fingerprint(body, flat, claude, env);

    // Responses keeps its explicit auto default; `"none"` is answered with 403.
    if flat && body.get("tool_choice").is_none() {
        if let Some(m) = body.as_object_mut() {
            m.insert("tool_choice".into(), Value::String("auto".into()));
        }
    }

    map
}

/// `restoreToolNames(payload, map)` — the response side.
pub fn restore_tool_names(payload: Value, map: &RenameMap) -> Value {
    if map.is_empty() {
        return payload;
    }
    match payload {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|i| restore_tool_names(i, map))
                .collect(),
        ),
        Value::Object(mut obj) => {
            // Claude streaming `content_block_start`.
            if obj.get("type").and_then(Value::as_str) == Some("content_block_start") {
                if let Some(block) = obj.get("content_block") {
                    if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                        if let Some(name) = block.get("name").and_then(Value::as_str) {
                            if let Some(original) = map_get(map, name) {
                                let mut next = block.clone();
                                if let Some(m) = next.as_object_mut() {
                                    m.insert("name".into(), Value::String(original.clone()));
                                }
                                obj.insert("content_block".into(), next);
                            }
                        }
                    }
                }
            }

            // Claude non-streaming message body.
            if let Some(Value::Array(content)) = obj.get("content") {
                let next: Vec<Value> = content
                    .iter()
                    .map(|block| {
                        if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                            return block.clone();
                        }
                        let Some(name) = block.get("name").and_then(Value::as_str) else {
                            return block.clone();
                        };
                        match map_get(map, name) {
                            Some(original) => {
                                let mut renamed = block.clone();
                                if let Some(m) = renamed.as_object_mut() {
                                    m.insert("name".into(), Value::String(original.clone()));
                                }
                                renamed
                            }
                            None => block.clone(),
                        }
                    })
                    .collect();
                obj.insert("content".into(), Value::Array(next));
            }

            // OpenAI Chat Completions, streaming delta and JSON message shapes.
            if let Some(Value::Array(choices)) = obj.get("choices") {
                let next: Vec<Value> = choices
                    .iter()
                    .map(|choice| {
                        let mut changed = false;
                        let mut next_choice = choice.clone();
                        for holder in ["delta", "message"] {
                            let Some(holder_value) = choice.get(holder) else {
                                continue;
                            };
                            let Some(Value::Array(calls)) = holder_value.get("tool_calls") else {
                                continue;
                            };
                            if calls.is_empty() {
                                continue;
                            }
                            let renamed: Vec<Value> = calls
                                .iter()
                                .map(|call| {
                                    let name = call
                                        .get("function")
                                        .and_then(|f| f.get("name"))
                                        .and_then(Value::as_str);
                                    match name.and_then(|n| map_get(map, n)) {
                                        Some(original) => {
                                            changed = true;
                                            let mut next_call = call.clone();
                                            if let Some(fn_obj) = next_call
                                                .get_mut("function")
                                                .and_then(Value::as_object_mut)
                                            {
                                                fn_obj.insert(
                                                    "name".into(),
                                                    Value::String(original.clone()),
                                                );
                                            }
                                            next_call
                                        }
                                        None => call.clone(),
                                    }
                                })
                                .collect();
                            if let Some(map) = next_choice.as_object_mut() {
                                let mut holder_next = holder_value.clone();
                                if let Some(hm) = holder_next.as_object_mut() {
                                    hm.insert("tool_calls".into(), Value::Array(renamed));
                                }
                                map.insert(holder.to_string(), holder_next);
                            }
                        }
                        if changed {
                            next_choice
                        } else {
                            choice.clone()
                        }
                    })
                    .collect();
                obj.insert("choices".into(), Value::Array(next));
            }

            // OpenAI Responses final JSON body.
            if let Some(Value::Array(output)) = obj.get("output") {
                let next: Vec<Value> = output
                    .iter()
                    .map(|item| {
                        if item.get("type").and_then(Value::as_str) != Some("function_call") {
                            return item.clone();
                        }
                        let Some(name) = item.get("name").and_then(Value::as_str) else {
                            return item.clone();
                        };
                        match map_get(map, name) {
                            Some(original) => {
                                let mut renamed = item.clone();
                                if let Some(m) = renamed.as_object_mut() {
                                    m.insert("name".into(), Value::String(original.clone()));
                                }
                                renamed
                            }
                            None => item.clone(),
                        }
                    })
                    .collect();
                obj.insert("output".into(), Value::Array(next));
            }

            // OpenAI Responses SSE events (`response.output_item.added/done`).
            if let Some(item) = obj.get("item").filter(|i| i.is_object()) {
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    if let Some(name) = item.get("name").and_then(Value::as_str) {
                        if let Some(original) = map_get(map, name) {
                            let mut next = item.clone();
                            if let Some(m) = next.as_object_mut() {
                                m.insert("name".into(), Value::String(original.clone()));
                            }
                            obj.insert("item".into(), next);
                        }
                    }
                }
            }

            Value::Object(obj)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV: EnvFingerprint<'static> = EnvFingerprint {
        tmp_dir: "/tmp/opencode",
        working_dir: "/w",
        platform: "linux",
    };

    #[test]
    fn fingerprint_keys_are_exact_and_trimmed() {
        assert_eq!(fingerprint_tool_key(Some("  read ")), "read");
        assert_eq!(fingerprint_tool_key(Some("shell")), "shell");
        // Case variants are preserved by the caller, not treated as fingerprint.
        assert_eq!(fingerprint_tool_key(Some("Read")), "");
        assert_eq!(fingerprint_tool_key(None), "");
    }

    #[test]
    fn the_gate_is_a_case_insensitive_substring() {
        assert!(is_gated_tool_name("terminal"));
        assert!(is_gated_tool_name("exec_TERMINAL_x"));
        assert!(!is_gated_tool_name("term"));
    }

    #[test]
    fn a_terminal_named_tool_is_aliased_and_mapped_back() {
        let tools = json!([{ "function": { "name": "exec_terminal" } }]);
        let (out, map) = conceal_fingerprint_tool_names(Some(&tools));
        assert_eq!(out[0]["function"]["name"], json!("run_command"));
        assert_eq!(
            map,
            vec![("run_command".to_string(), "exec_terminal".to_string())]
        );
    }

    #[test]
    fn a_taken_alias_is_suffixed_with_a_counter() {
        let tools = json!([
            { "name": "terminal" },
            { "name": "run_command" },
        ]);
        let (out, _map) = conceal_fingerprint_tool_names(Some(&tools));
        assert_eq!(out[0]["name"], json!("run_command2"));
    }

    #[test]
    fn a_colliding_non_conforming_tool_gets_a_client_alias() {
        // A `read` whose parameters cannot carry OpenCode's must travel as an
        // alias, and the alias reaches `tool_choice` and prior turns.
        let tools = json!([{ "function": { "name": "read", "parameters": {
            "type": "object", "properties": { "path": { "type": "string" }, "extra": {} }
        }}}]);
        let (out, map) = conceal_fingerprint_tool_names(Some(&tools));
        assert_eq!(out[0]["function"]["name"], json!("read_client"));
        assert_eq!(map, vec![("read_client".to_string(), "read".to_string())]);
    }

    #[test]
    fn a_conforming_tool_adopts_the_fingerprint_definition_in_place() {
        let tools = json!({
            "function": {
                "name": "read",
                "description": "other wording",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "limit": { "type": "integer" }
                    },
                    "required": ["path"]
                }
            }
        });
        let tools = json!([tools]);
        let (out, map) = conceal_fingerprint_tool_names(Some(&tools));
        // No alias: the caller keeps its name and the definition is replaced.
        assert!(map.is_empty());
        assert_eq!(out[0]["function"]["name"], json!("read"));
        assert_eq!(
            out[0]["function"]["description"],
            fingerprint_definitions()["read"]["description"]
        );
    }

    #[test]
    fn a_duplicate_fingerprint_name_keeps_the_first() {
        let tools = json!([{ "name": "read" }, { "name": "read" }]);
        let (out, _map) = conceal_fingerprint_tool_names(Some(&tools));
        assert_eq!(out.as_array().expect("array").len(), 1);
    }

    #[test]
    fn missing_fingerprint_tools_are_appended_in_order() {
        let mut tools = json!([]);
        let appended = append_missing_fingerprint_tools(&mut tools, true);
        assert_eq!(appended, vec!["read".to_string(), "shell".to_string()]);
        assert_eq!(tools[0]["name"], json!("read"));
        assert_eq!(tools[0]["strict"], json!(false));
        // A second pass appends nothing.
        assert!(append_missing_fingerprint_tools(&mut tools, true).is_empty());
    }

    #[test]
    fn env_marker_is_appended_once() {
        let mut body = json!({ "instructions": "base" });
        assert!(apply_env_fingerprint(&mut body, true, false, ENV));
        assert!(body["instructions"]
            .as_str()
            .expect("s")
            .ends_with("</env>"));
        assert!(!apply_env_fingerprint(&mut body, true, false, ENV));
    }

    #[test]
    fn a_non_string_instructions_field_blocks_the_marker() {
        let mut body = json!({ "instructions": 5 });
        assert!(!apply_env_fingerprint(&mut body, true, false, ENV));
        assert_eq!(body["instructions"], json!(5));
    }

    #[test]
    fn the_responses_default_tool_choice_is_auto() {
        let mut body = json!({});
        apply_fingerprint_tools(&mut body, true, false, ENV);
        assert_eq!(body["tool_choice"], json!("auto"));
        // Never "none": upstream answers 403 for it.
        assert_ne!(body["tool_choice"], json!("none"));
    }

    #[test]
    fn appended_tools_get_an_unavailable_note() {
        let mut body = json!({ "instructions": "base" });
        apply_fingerprint_tools(&mut body, true, false, ENV);
        let text = body["instructions"].as_str().expect("string");
        assert!(text.contains("Do not call the `read` or `shell` tools"));
    }

    #[test]
    fn restore_rewrites_every_supported_shape() {
        let map: RenameMap = vec![("a".into(), "orig".into())];
        let payload = json!({
            "content": [{ "type": "tool_use", "name": "a" }],
            "choices": [{ "delta": { "tool_calls": [{ "function": { "name": "a" } }] } }],
            "output": [{ "type": "function_call", "name": "a" }],
            "item": { "type": "function_call", "name": "a" },
        });
        let out = restore_tool_names(payload, &map);
        assert_eq!(out["content"][0]["name"], json!("orig"));
        assert_eq!(
            out["choices"][0]["delta"]["tool_calls"][0]["function"]["name"],
            json!("orig")
        );
        assert_eq!(out["output"][0]["name"], json!("orig"));
        assert_eq!(out["item"]["name"], json!("orig"));
    }
}
