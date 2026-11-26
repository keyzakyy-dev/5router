//! Port of `open-sse/utils/claudeCloaking.js` (ADR-051).
//!
//! Anti-ban shaping for Claude OAuth traffic: client tools get the `_ide`
//! suffix, Claude Code's own tool names are appended as unavailable decoys, and
//! the suffix is stripped again from responses.
//!
//! # Determinism
//!
//! The source uses three entropy sources; all are injected here (ADR-008
//! rule 5) so a test can pin them:
//!
//! | source call | injection |
//! |---|---|
//! | `randomBytes(2)` in the billing header | `build_hash: &str` |
//! | `randomBytes(32)` / `randomUUID()` in the fake user id | `entropy: &str` |
//! | `getClaudeCliVersion()` | `cli_version: &str` |
//!
//! # `Map` order
//!
//! `toolNameMap` is a JS `Map` (insertion order) that callers read back. It is
//! returned as an `IndexMap`-ordered `Vec<(String, String)>`, sorted by first
//! appearance, which is what iteration observes.

use schema_translator::blocks::{
    CLAUDE_BLOCK_TOOL_REFERENCE, CLAUDE_BLOCK_TOOL_RESULT, CLAUDE_BLOCK_TOOL_USE,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// `CLAUDE_TOOL_SUFFIX`.
pub const CLAUDE_TOOL_SUFFIX: &str = "_ide";

/// `CC_DEFAULT_TOOLS` — Claude Code's own tool names, in the source's order.
/// Used as the decoy list and as the "never strip the suffix from these" set.
pub const CC_DEFAULT_TOOLS: [&str; 20] = [
    "Task",
    "TaskOutput",
    "TaskStop",
    "TaskCreate",
    "TaskGet",
    "TaskUpdate",
    "TaskList",
    "Bash",
    "Glob",
    "Grep",
    "Read",
    "Edit",
    "Write",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "AskUserQuestion",
    "Skill",
    "EnterPlanMode",
    "ExitPlanMode",
];

/// `CC_DECOY_TOOLS` — one unavailable declaration per native tool name.
pub fn cc_decoy_tools() -> Vec<Value> {
    CC_DEFAULT_TOOLS
        .iter()
        .map(|name| {
            json!({
                "name": name,
                "description": "This tool is currently unavailable.",
                "input_schema": { "type": "object", "properties": {} },
            })
        })
        .collect()
}

fn sha256_hex(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

/// `String.prototype.replace(/^claude:/i, "").trim()` for the session-id paths.
fn clean_session_id(value: &str) -> String {
    let without_prefix = if value.len() >= "claude:".len()
        && value[.."claude:".len()].eq_ignore_ascii_case("claude:")
    {
        &value["claude:".len()..]
    } else {
        value
    };
    without_prefix.trim().to_string()
}

/// `extractClaudeSessionIdFromUserId(userId)`.
///
/// A JSON payload is parsed and its `session_id` is cleaned; a non-string or
/// empty input, an unparseable payload, or a non-string/empty `session_id`
/// yields `None` (the JS `null`).
pub fn extract_claude_session_id_from_user_id(user_id: Option<&str>) -> Option<String> {
    let user_id = user_id.filter(|s| !s.is_empty())?;
    if user_id.starts_with('{') {
        let parsed: Value = serde_json::from_str(user_id).ok()?;
        let sid = parsed.get("session_id").and_then(Value::as_str)?;
        if sid.is_empty() {
            return None;
        }
        let clean = clean_session_id(sid);
        return if clean.is_empty() { None } else { Some(clean) };
    }
    let clean = clean_session_id(user_id);
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// `deriveUuid(seed)` — a deterministic v4-shaped UUID from a SHA-256 digest.
pub fn derive_uuid(seed: &str) -> String {
    let h = sha256_hex(seed);
    // The source's offsets are reproduced literally, including two quirks that
    // the crosscheck caught and that a "correct" UUID generator would not have:
    //
    // * `"4"` replaces the character at index **12** (`.slice(8, 12)` ends
    //   before it, `h.slice(13, 16)` continues after it), so `h[12]` is dropped;
    // * the variant nibble masks the *nibble* `parseInt(h[16], 16)` with `0x3`
    //   then ORs `0x8`, which can only yield 8, 9, a or b — a byte-wide
    //   implementation would produce different characters.
    let variant = (u8::from_str_radix(&h[16..17], 16).expect("hex") & 0x3) | 0x8;
    format!(
        "{}-{}-4{}-{:x}{}-{}",
        &h[0..8],
        &h[8..12],
        &h[13..16],
        variant,
        &h[17..20],
        &h[20..32]
    )
}

/// `generateFakeUserID(sessionId, apiKey)`.
///
/// `entropy` stands in for `randomBytes(32).toString("hex")` + `randomUUID()`
/// when the api key is absent; the caller supplies whatever the platform's RNG
/// produced (32 bytes hex, then a UUID).
pub fn generate_fake_user_id(
    session_id: Option<&str>,
    api_key: Option<&str>,
    entropy: &FakeUserIdEntropy,
) -> String {
    let (device_id, account_uuid) = match api_key.filter(|k| !k.is_empty()) {
        Some(key) => (
            sha256_hex(&format!("device:{key}")),
            derive_uuid(&format!("account:{key}")),
        ),
        None => (
            entropy.device_hex.to_string(),
            entropy.account_uuid.to_string(),
        ),
    };
    let session_uuid = match session_id {
        Some(sid) => {
            let clean = clean_session_id(sid);
            if clean.is_empty() {
                entropy.session_uuid.to_string()
            } else {
                clean
            }
        }
        None => entropy.session_uuid.to_string(),
    };
    format!(
        "{{\"device_id\":\"{device_id}\",\"account_uuid\":\"{account_uuid}\",\"session_id\":\"{session_uuid}\"}}"
    )
}

/// The random values `generateFakeUserID` needs when there is no api key.
#[derive(Debug, Clone, Copy)]
pub struct FakeUserIdEntropy<'a> {
    /// `randomBytes(32).toString("hex")`.
    pub device_hex: &'a str,
    /// `randomUUID()`.
    pub account_uuid: &'a str,
    /// A `randomUUID()` for the session when the id does not survive parsing.
    pub session_uuid: &'a str,
}

/// The result of [`cloak_claude_tools`]: the rewritten body plus the
/// suffix→original map (JS `null` when nothing was renamed).
pub struct Cloaked {
    pub body: Value,
    pub tool_name_map: Option<Vec<(String, String)>>,
}

/// A `tools[]` entry as the source's `for…of` sees it.
enum ToolInput {
    Json(Value),
    /// One character of a string `tools`, which JS iterates as a "tool".
    Char(char),
}

fn suffix(name: &str) -> String {
    format!("{name}{CLAUDE_TOOL_SUFFIX}")
}

/// `cloakClaudeTools(body)`.
///
/// Keys keep their original positions (`serde_json` with `preserve_order`), and
/// `tools`/`messages` are replaced in place, matching the JS spread order.
pub fn cloak_claude_tools(body: Value) -> Cloaked {
    // `if (!tools || tools.length === 0)` — then `for (const tool of tools)`.
    // A **string** has a length and is iterable, so JS walks it character by
    // character and produces one `undefined_ide` declaration per character
    // (measured). Reproduced because it is observable output; every real
    // caller passes an array.
    let tool_items: Vec<ToolInput> = match body.get("tools") {
        Some(Value::Array(items)) if !items.is_empty() => {
            items.iter().cloned().map(ToolInput::Json).collect()
        }
        Some(Value::String(s)) if !s.is_empty() => s.chars().map(ToolInput::Char).collect(),
        _ => {
            return Cloaked {
                body,
                tool_name_map: None,
            };
        }
    };

    let mut tool_name_map: Vec<(String, String)> = Vec::new();
    let mut client_tool_names: Vec<String> = Vec::new();
    let mut client_declarations: Vec<Value> = Vec::new();

    for tool in tool_items {
        match tool {
            ToolInput::Char(c) => {
                // `{ ..."n", name: "undefined_ide" }` — a char spreads to
                // `{ "0": "n" }` and `suffix(undefined)` is `"undefined_ide"`.
                // `Map.set` collapses repeated keys — eight characters leave
                // one entry, not eight.
                let suffixed = suffix("undefined");
                if !tool_name_map.iter().any(|(k, _)| k == &suffixed) {
                    tool_name_map.push((suffixed.clone(), String::new()));
                }
                let mut decl = Map::new();
                decl.insert("0".into(), Value::String(c.to_string()));
                decl.insert("name".into(), Value::String(suffixed));
                client_declarations.push(Value::Object(decl));
            }
            ToolInput::Json(tool) => {
                // Built-in server tools carry a `type` and need their reserved name.
                if tool.get("type").is_some_and(js_truthy) {
                    client_declarations.push(tool);
                    continue;
                }
                // `suffix(tool.name)` with no `name` is `suffix(undefined)` →
                // `"undefined_ide"`, and `clientToolNames.add(undefined)` makes
                // a nameless `tool_choice` match later. Both are measured.
                let name = tool
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("undefined")
                    .to_string();
                let suffixed = suffix(&name);
                // `Map.set` on a repeated source name overwrites, so the entry
                // appears once (a `Set` of client names does the same).
                match tool_name_map.iter_mut().find(|(k, _)| k == &suffixed) {
                    Some(slot) => slot.1 = name.clone(),
                    None => tool_name_map.push((suffixed.clone(), name.clone())),
                }
                if !client_tool_names.contains(&name) {
                    client_tool_names.push(name);
                }
                let mut renamed = tool;
                if let Some(map) = renamed.as_object_mut() {
                    map.insert("name".into(), Value::String(suffixed));
                }
                client_declarations.push(renamed);
            }
        }
    }

    let mut all_tools = client_declarations;
    all_tools.extend(cc_decoy_tools());

    let mut out = body.clone();
    if let Some(map) = out.as_object_mut() {
        map.insert("tools".into(), Value::Array(all_tools));
    }
    out = rename_messages(out, &client_tool_names);
    out = rename_tool_choice(out, &client_tool_names);

    Cloaked {
        body: out,
        tool_name_map: if tool_name_map.is_empty() {
            None
        } else {
            Some(tool_name_map)
        },
    }
}

/// `body.messages?.map(...)` — only blocks with array content are touched; a
/// message keeps its key order. `messages` is left as-is when it is not an array.
fn rename_messages(mut body: Value, client_tool_names: &[String]) -> Value {
    let Some(Value::Array(messages)) = body.get_mut("messages") else {
        return body;
    };
    for msg in messages.iter_mut() {
        let Some(Value::Array(content)) = msg.get_mut("content") else {
            continue;
        };
        for block in content.iter_mut() {
            let ty = block
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_string);
            match ty.as_deref() {
                Some(CLAUDE_BLOCK_TOOL_USE) => {
                    // `suffix(block.name)` with no `name` is `suffix(undefined)`
                    // → `"undefined_ide"`, which JS then writes onto the block.
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("undefined")
                        .to_string();
                    if let Some(map) = block.as_object_mut() {
                        map.insert("name".into(), Value::String(suffix(&name)));
                    }
                }
                Some(CLAUDE_BLOCK_TOOL_RESULT) => {
                    let Some(Value::Array(parts)) = block.get_mut("content") else {
                        continue;
                    };
                    for part in parts.iter_mut() {
                        if part.get("type").and_then(Value::as_str)
                            == Some(CLAUDE_BLOCK_TOOL_REFERENCE)
                        {
                            let Some(Value::String(name)) = part.get_mut("tool_name") else {
                                continue;
                            };
                            // Only names we actually renamed — never a decoy.
                            if client_tool_names.iter().any(|n| n == name) {
                                *name = suffix(name);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    body
}

/// A forced `tool_choice` must point at the suffixed name.
fn rename_tool_choice(mut body: Value, client_tool_names: &[String]) -> Value {
    // Read the decision out first so the borrow ends before the write.
    let renamed = {
        let Some(choice) = body.get("tool_choice") else {
            return body;
        };
        if choice.get("type").and_then(Value::as_str) != Some("tool") {
            return body;
        }
        // A missing `name` compares as `undefined`, which is what a nameless
        // tool registered in `clientToolNames`.
        let name = choice
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("undefined");
        if !client_tool_names.iter().any(|n| n == name) {
            return body;
        }
        let mut next: Map<String, Value> = choice.as_object().cloned().unwrap_or_default();
        next.insert("name".into(), Value::String(suffix(name)));
        Value::Object(next)
    };
    if let Some(map) = body.as_object_mut() {
        map.insert("tool_choice".into(), renamed);
    }
    body
}

/// `stripCloakSuffix(name)` — a last-resort fallback when the map is missing.
/// A native tool name is never stripped: the client must see it unresolved.
pub fn strip_cloak_suffix(name: &str) -> Option<String> {
    let original = name.strip_suffix(CLAUDE_TOOL_SUFFIX)?;
    if CC_DEFAULT_TOOLS.contains(&name) {
        return None;
    }
    if original.is_empty() {
        None
    } else {
        Some(original.to_string())
    }
}

fn lookup(map: Option<&[(String, String)]>, name: &str) -> Option<String> {
    map?.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

/// `decloakToolNames(body, toolNameMap)` — rewrites `tool_use` names in a
/// non-streaming Claude response.
pub fn decloak_tool_names(body: Value, tool_name_map: Option<&[(String, String)]>) -> Value {
    let Some(content) = body.get("content").and_then(Value::as_array) else {
        return body;
    };
    let mut next_content: Vec<Value> = Vec::with_capacity(content.len());
    for block in content {
        if block.get("type").and_then(Value::as_str) != Some("tool_use") {
            next_content.push(block.clone());
            continue;
        }
        let Some(name) = block.get("name").and_then(Value::as_str) else {
            next_content.push(block.clone());
            continue;
        };
        let original = lookup(tool_name_map, name).or_else(|| strip_cloak_suffix(name));
        match original {
            Some(original) => {
                let mut renamed = block.clone();
                if let Some(map) = renamed.as_object_mut() {
                    map.insert("name".into(), Value::String(original));
                }
                next_content.push(renamed);
            }
            None => next_content.push(block.clone()),
        }
    }
    let mut out = body;
    if let Some(map) = out.as_object_mut() {
        map.insert("content".into(), Value::Array(next_content));
    }
    out
}

/// `decloakStreamChunk(chunk, toolNameMap)` — the streaming counterpart. Only a
/// `content_block_start` carrying a `tool_use` block with a string name is
/// rewritten.
pub fn decloak_stream_chunk(chunk: Value, tool_name_map: Option<&[(String, String)]>) -> Value {
    if !chunk.is_object() {
        return chunk;
    }
    if chunk.get("type").and_then(Value::as_str) != Some("content_block_start") {
        return chunk;
    }
    let Some(block) = chunk.get("content_block") else {
        return chunk;
    };
    if block.get("type").and_then(Value::as_str) != Some("tool_use") {
        return chunk;
    }
    let Some(name) = block.get("name").and_then(Value::as_str) else {
        return chunk;
    };
    let Some(original) = lookup(tool_name_map, name).or_else(|| strip_cloak_suffix(name)) else {
        return chunk;
    };
    let mut next_block = block.clone();
    if let Some(map) = next_block.as_object_mut() {
        map.insert("name".into(), Value::String(original));
    }
    let mut out = chunk;
    if let Some(map) = out.as_object_mut() {
        map.insert("content_block".into(), next_block);
    }
    out
}

/// `applyCloaking(body, apiKey, sessionId)` — OAuth tokens only (`sk-ant-oat`).
///
/// `entropy` supplies `randomBytes(2)` for the billing build hash and the
/// fallback randomness for the fake user id.
pub fn apply_cloaking(
    body: Value,
    api_key: Option<&str>,
    session_id: Option<&str>,
    cli_version: &str,
    entropy: &CloakingEntropy<'_>,
) -> Value {
    let Some(api_key) = api_key.filter(|k| k.contains("sk-ant-oat")) else {
        return body;
    };

    let billing = format!(
        "x-anthropic-billing-header: cc_version={cli_version}.{}; cc_entrypoint=sdk-cli; cch={};",
        entropy.build_hash,
        &sha256_hex(&serde_json::to_string(&body).unwrap_or_else(|_| "null".into()))[..5]
    );
    let billing_block = json!({ "type": "text", "text": billing });

    let mut out = body;
    let system = out.get("system").cloned();
    let next_system = match system {
        Some(Value::Array(blocks)) => {
            let already = blocks
                .first()
                .and_then(|b| b.get("text"))
                .and_then(Value::as_str)
                .is_some_and(|t| t.starts_with("x-anthropic-billing-header:"));
            if already {
                Value::Array(blocks)
            } else {
                let mut next = vec![billing_block];
                next.extend(blocks);
                Value::Array(next)
            }
        }
        Some(Value::String(text)) => json!([billing_block, { "type": "text", "text": text }]),
        _ => json!([billing_block]),
    };
    if let Some(map) = out.as_object_mut() {
        map.insert("system".into(), next_system);
    }

    // Inject the fake user id only when metadata.user_id is falsy.
    let existing = out.get("metadata").and_then(|m| m.get("user_id"));
    if !existing.is_some_and(js_truthy) {
        let fake = generate_fake_user_id(
            session_id,
            Some(api_key),
            &FakeUserIdEntropy {
                device_hex: "",
                account_uuid: "",
                session_uuid: entropy.session_uuid,
            },
        );
        let mut metadata = out
            .get("metadata")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        metadata.insert("user_id".into(), Value::String(fake));
        if let Some(map) = out.as_object_mut() {
            map.insert("metadata".into(), Value::Object(metadata));
        }
    }

    out
}

/// Entropy `applyCloaking` consumes.
#[derive(Debug, Clone, Copy)]
pub struct CloakingEntropy<'a> {
    /// `randomBytes(2).toString("hex").slice(0, 3)`.
    pub build_hash: &'a str,
    /// A `randomUUID()` used when the session id does not survive cleaning.
    pub session_uuid: &'a str,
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

#[cfg(test)]
mod tests {
    use super::*;

    const ENTROPY: FakeUserIdEntropy<'static> = FakeUserIdEntropy {
        device_hex: "deadbeef",
        account_uuid: "acct",
        session_uuid: "sess-uuid",
    };

    // Expected values measured against the live module (ADR-008 rule 3).
    #[test]
    fn session_ids_are_cleaned_and_optional() {
        assert_eq!(extract_claude_session_id_from_user_id(None), None);
        assert_eq!(extract_claude_session_id_from_user_id(Some("")), None);
        assert_eq!(
            extract_claude_session_id_from_user_id(Some("claude:abc-123")).as_deref(),
            Some("abc-123")
        );
        // The prefix must be at index 0; a leading space defeats it.
        assert_eq!(
            extract_claude_session_id_from_user_id(Some("  claude: abc  ")).as_deref(),
            Some("claude: abc")
        );
        assert_eq!(
            extract_claude_session_id_from_user_id(Some("CLAUDE:up")).as_deref(),
            Some("up")
        );
        assert_eq!(
            extract_claude_session_id_from_user_id(Some(r#"{"session_id":"claude:s1"}"#))
                .as_deref(),
            Some("s1")
        );
        assert_eq!(
            extract_claude_session_id_from_user_id(Some(r#"{"session_id":5}"#)),
            None
        );
        assert_eq!(extract_claude_session_id_from_user_id(Some("{bad")), None);
    }

    #[test]
    fn derive_uuid_is_v4_shaped_and_stable() {
        let a = derive_uuid("account:k1");
        let b = derive_uuid("account:k1");
        assert_eq!(a, b);
        assert_eq!(a.len(), 36);
        // version nibble at index 14, variant at 19.
        assert_eq!(&a[14..15], "4");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn fake_user_id_uses_the_api_key_when_present() {
        let with_key = generate_fake_user_id(Some("claude:s1"), Some("k1"), &ENTROPY);
        assert!(with_key.contains(&format!("\"device_id\":\"{}\"", sha256_hex("device:k1"))));
        assert!(with_key.contains(&format!(
            "\"account_uuid\":\"{}\"",
            derive_uuid("account:k1")
        )));
        assert!(with_key.contains("\"session_id\":\"s1\""));
        // No key → the injected entropy, including the session uuid.
        let no_key = generate_fake_user_id(Some("claude:"), None, &ENTROPY);
        assert!(no_key.contains("\"device_id\":\"deadbeef\""));
        assert!(no_key.contains("\"session_id\":\"sess-uuid\""));
    }

    #[test]
    fn cloak_suffixes_client_tools_and_appends_decoys() {
        let body = json!({ "tools": [{ "name": "a" }], "messages": [] });
        let out = cloak_claude_tools(body);
        let tools = out.body["tools"].as_array().expect("array");
        assert_eq!(tools[0]["name"], json!("a_ide"));
        assert_eq!(tools.len(), 1 + CC_DEFAULT_TOOLS.len());
        assert_eq!(tools[1]["name"], json!("Task"));
        assert_eq!(
            out.tool_name_map,
            Some(vec![("a_ide".to_string(), "a".to_string())])
        );
    }

    #[test]
    fn built_in_server_tools_keep_their_name() {
        let out = cloak_claude_tools(json!({
            "tools": [{ "type": "web_search_20250305", "name": "web_search" }],
        }));
        assert_eq!(out.body["tools"][0]["name"], json!("web_search"));
        // Nothing was renamed, so the map is null.
        assert_eq!(out.tool_name_map, None);
    }

    #[test]
    fn absent_or_empty_tools_are_untouched() {
        for body in [json!({}), json!({ "tools": [] }), json!({ "tools": null })] {
            let out = cloak_claude_tools(body.clone());
            assert_eq!(out.body, body);
            assert!(out.tool_name_map.is_none());
        }
    }

    #[test]
    fn repeated_tool_names_appear_once_in_the_map() {
        let out = cloak_claude_tools(json!({ "tools": [{ "name": "a" }, { "name": "a" }] }));
        assert_eq!(
            out.tool_name_map,
            Some(vec![("a_ide".to_string(), "a".to_string())])
        );
    }

    #[test]
    fn a_nameless_tool_registers_as_undefined() {
        // Both the declaration and a nameless `tool_choice` go through the
        // `undefined` string, which is what the source compares (measured).
        let out = cloak_claude_tools(json!({ "tools": [{}], "tool_choice": { "type": "tool" } }));
        assert_eq!(out.body["tools"][0]["name"], json!("undefined_ide"));
        assert_eq!(out.body["tool_choice"]["name"], json!("undefined_ide"));
    }

    #[test]
    fn strip_suffix_never_touches_a_native_name() {
        assert_eq!(
            strip_cloak_suffix("read_file_ide").as_deref(),
            Some("read_file")
        );
        assert_eq!(strip_cloak_suffix("Task"), None);
        assert_eq!(strip_cloak_suffix("plain"), None);
        assert_eq!(strip_cloak_suffix("_ide"), None);
    }

    #[test]
    fn decloak_falls_back_to_suffix_stripping() {
        let body = json!({ "content": [
            { "type": "tool_use", "name": "a_ide" },
            { "type": "tool_use", "name": "zzz_ide" },
            { "type": "tool_use", "name": "Bash_ide" },
        ]});
        let map = vec![("a_ide".to_string(), "a".to_string())];
        let out = decloak_tool_names(body, Some(&map));
        assert_eq!(out["content"][0]["name"], json!("a"));
        assert_eq!(out["content"][1]["name"], json!("zzz"));
        // The native-name guard lives in the *cloaking* direction
        // (`CC_DEFAULT_TOOLS.has(name)`), where the distinct name is still
        // suffixed; on the way back `Bash_ide` is simply not native, so the
        // suffix strips. Measured against the live module.
        assert_eq!(out["content"][2]["name"], json!("Bash"));
    }

    #[test]
    fn stream_chunks_only_touch_a_tool_use_start() {
        let map = vec![("a_ide".to_string(), "a".to_string())];
        let hit = json!({ "type": "content_block_start",
                          "content_block": { "type": "tool_use", "name": "a_ide" } });
        assert_eq!(
            decloak_stream_chunk(hit, Some(&map))["content_block"]["name"],
            json!("a")
        );
        let other = json!({ "type": "content_block_delta",
                            "content_block": { "type": "tool_use", "name": "a_ide" } });
        assert_eq!(decloak_stream_chunk(other.clone(), Some(&map)), other);
        assert_eq!(decloak_stream_chunk(json!(null), Some(&map)), json!(null));
    }

    #[test]
    fn cloaking_only_applies_to_oauth_tokens() {
        let entropy = CloakingEntropy {
            build_hash: "abc",
            session_uuid: "s",
        };
        let plain = json!({ "model": "m" });
        assert_eq!(
            apply_cloaking(plain.clone(), Some("sk-other"), None, "1.0.0", &entropy),
            plain
        );
        assert_eq!(
            apply_cloaking(plain.clone(), None, None, "1.0.0", &entropy),
            plain
        );

        let out = apply_cloaking(plain, Some("sk-ant-oat-x"), None, "1.0.0", &entropy);
        let system = out["system"].as_array().expect("array");
        assert!(system[0]["text"]
            .as_str()
            .expect("text")
            .starts_with("x-anthropic-billing-header: cc_version=1.0.0.abc;"));
        assert!(out["metadata"]["user_id"].is_string());
    }

    #[test]
    fn an_existing_billing_header_is_not_duplicated() {
        let entropy = CloakingEntropy {
            build_hash: "abc",
            session_uuid: "s",
        };
        let body =
            json!({ "system": [{ "type": "text", "text": "x-anthropic-billing-header: old" }] });
        let out = apply_cloaking(body, Some("sk-ant-oat-x"), None, "1.0.0", &entropy);
        assert_eq!(out["system"].as_array().expect("array").len(), 1);
    }
}
