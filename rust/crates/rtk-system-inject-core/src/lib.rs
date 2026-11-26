//! Port of `open-sse/rtk/systemInject.js` plus the three injector wrappers
//! (`caveman.js`, `ponytail.js`, `customPrompt.js`) — ADR-049.
//!
//! Every function mutates a `serde_json::Value` body in place, exactly as the
//! source mutates the request object. **Fail-open** is the contract: the source
//! wraps each branch in `try { … } catch {}`, so an unexpected shape must leave
//! the body untouched rather than error. Here a wrong shape is simply a no-op.
//!
//! The `try`/`catch` around property *writes* (frozen objects, Proxies) has no
//! Rust counterpart: a `Value` that passed `try_from_js` is always writable, so
//! those guards reduce to "nothing to guard".

use formats_core::{ANTIGRAVITY, CLAUDE, GEMINI, GEMINI_CLI, KIRO, VERTEX};
use schema_translator::blocks::{
    CLAUDE_BLOCK_TEXT, OPENAI_BLOCK_TEXT, RESPONSES_ITEM_INPUT_TEXT, RESPONSES_ITEM_MESSAGE,
};
use schema_translator::roles::{ROLE_DEVELOPER, ROLE_SYSTEM};
use serde_json::{json, Value};

/// `SEP` — the separator between the existing text and the injected prompt,
/// and the unit `hasPrompt` splits on for idempotency.
const SEP: &str = "\n\n";

/// `injectSystemPrompt(body, format, prompt)`.
pub fn inject_system_prompt(body: &mut Value, format: &str, prompt: &str) {
    // `if (!body || !prompt) return; if (typeof body !== "object") return;`
    if prompt.is_empty() || !body.is_object() {
        return;
    }

    if is_kiro_body(body) || format == KIRO {
        inject_kiro_system(body, prompt);
        return;
    }
    if format == CLAUDE {
        inject_claude_system(body, prompt);
        return;
    }
    if matches!(format, GEMINI | GEMINI_CLI | VERTEX | ANTIGRAVITY) {
        inject_gemini_system(body, prompt);
        return;
    }

    // Dispatch by wire shape for OpenAI-shaped formats; `instructions` wins.
    if get(body, "instructions").is_some_and(Value::is_string) {
        inject_instructions_system(body, prompt);
        return;
    }
    if get(body, "messages").is_some_and(Value::is_array) {
        inject_chat_system(body, prompt);
        return;
    }
    if get(body, "input").is_some_and(Value::is_array) {
        inject_responses_input_system(body, prompt);
    }
    // A string `input` stays untouched, and an empty body is a no-op.
}

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

fn get_mut<'a>(v: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    v.as_object_mut().and_then(|o| o.get_mut(key))
}

/// `isKiroBody(body)` — a history turn, or a current user turn.
pub fn is_kiro_body(body: &Value) -> bool {
    let Some(cs) = get(body, "conversationState").filter(|c| c.is_object()) else {
        return false;
    };
    let history_turn = get(cs, "history")
        .and_then(Value::as_array)
        .is_some_and(|h| {
            h.iter().any(|it| {
                get(it, "userInputMessage").is_some_and(|v| !v.is_null())
                    || get(it, "assistantResponseMessage").is_some_and(|v| !v.is_null())
            })
        });
    history_turn
        || get(cs, "currentMessage")
            .and_then(|m| get(m, "userInputMessage"))
            .is_some_and(|v| !v.is_null())
}

/// `hasPrompt(haystack, prompt)` — exact segment match, not a substring.
fn has_prompt(haystack: Option<&str>, prompt: &str) -> bool {
    let Some(haystack) = haystack else {
        return false;
    };
    if haystack.is_empty() {
        return false;
    }
    if haystack == prompt {
        return true;
    }
    haystack.split(SEP).any(|s| s == prompt)
}

/// `dedupStringAppend(curr, prompt)`.
fn dedup_string_append(curr: &str, prompt: &str) -> String {
    if curr.is_empty() {
        return prompt.to_string();
    }
    if has_prompt(Some(curr), prompt) {
        return curr.to_string();
    }
    format!("{curr}{SEP}{prompt}")
}

// ---- OpenAI instructions string -------------------------------------------
fn inject_instructions_system(body: &mut Value, prompt: &str) {
    let Some(Value::String(curr)) = get(body, "instructions") else {
        return;
    };
    if has_prompt(Some(curr), prompt) {
        return;
    }
    let next = if curr.is_empty() {
        prompt.to_string()
    } else {
        format!("{curr}{SEP}{prompt}")
    };
    if let Some(slot) = get_mut(body, "instructions") {
        *slot = Value::String(next);
    }
}

// ---- Chat messages[] -------------------------------------------------------
fn inject_chat_system(body: &mut Value, prompt: &str) {
    let Some(Value::Array(arr)) = get(body, "messages") else {
        return;
    };
    if contains_prompt_in_messages(arr, prompt) {
        return;
    }
    let idx = arr.iter().position(is_system_or_developer);
    match idx {
        Some(idx) => {
            if let Some(Value::Array(arr)) = get_mut(body, "messages") {
                append_to_chat_message(&mut arr[idx], prompt);
            }
        }
        None => {
            let msg = json!({ "role": ROLE_SYSTEM, "content": prompt });
            if let Some(Value::Array(arr)) = get_mut(body, "messages") {
                arr.insert(0, msg);
            }
        }
    }
}

fn is_system_or_developer(m: &Value) -> bool {
    matches!(
        get(m, "role").and_then(Value::as_str),
        Some(ROLE_SYSTEM) | Some(ROLE_DEVELOPER)
    )
}

fn contains_prompt_in_messages(arr: &[Value], prompt: &str) -> bool {
    arr.iter()
        .filter(|m| is_system_or_developer(m))
        .any(|m| match get(m, "content") {
            Some(Value::String(c)) => has_prompt(Some(c), prompt),
            Some(Value::Array(parts)) => parts.iter().any(|p| {
                get(p, "text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| has_prompt(Some(t), prompt))
            }),
            _ => false,
        })
}

fn append_to_chat_message(msg: &mut Value, prompt: &str) {
    if !msg.is_object() {
        return;
    }
    match get_mut(msg, "content") {
        Some(Value::String(c)) => {
            let next = dedup_string_append(c, prompt);
            if next == *c {
                return;
            }
            if let Some(slot) = get_mut(msg, "content") {
                *slot = Value::String(next);
            }
        }
        Some(Value::Array(c)) => {
            // Already deduped at message level; guard block level too.
            if c.iter()
                .any(|b| get(b, "text").and_then(Value::as_str) == Some(prompt))
            {
                return;
            }
            c.push(json!({ "type": OPENAI_BLOCK_TEXT, "text": prompt }));
        }
        _ => {
            if let Some(slot) = get_mut(msg, "content") {
                *slot = Value::String(prompt.to_string());
            }
        }
    }
}

// ---- Responses input[] -----------------------------------------------------
fn inject_responses_input_system(body: &mut Value, prompt: &str) {
    let Some(Value::Array(arr)) = get(body, "input") else {
        return;
    };
    if contains_prompt_in_responses_input(arr, prompt) {
        return;
    }
    let idx = arr.iter().position(|m| {
        get(m, "type").and_then(Value::as_str) == Some(RESPONSES_ITEM_MESSAGE)
            && is_system_or_developer(m)
    });
    match idx {
        Some(idx) => {
            if let Some(Value::Array(arr)) = get_mut(body, "input") {
                append_to_responses_message(&mut arr[idx], prompt);
            }
        }
        None => {
            let msg = json!({
                "type": RESPONSES_ITEM_MESSAGE,
                "role": ROLE_SYSTEM,
                "content": [{ "type": RESPONSES_ITEM_INPUT_TEXT, "text": prompt }],
            });
            if let Some(Value::Array(arr)) = get_mut(body, "input") {
                arr.insert(0, msg);
            }
        }
    }
}

fn contains_prompt_in_responses_input(arr: &[Value], prompt: &str) -> bool {
    arr.iter()
        .filter(|item| get(item, "type").and_then(Value::as_str) == Some(RESPONSES_ITEM_MESSAGE))
        .filter(|item| is_system_or_developer(item))
        .any(|item| match get(item, "content") {
            Some(Value::String(c)) => has_prompt(Some(c), prompt),
            Some(Value::Array(parts)) => parts.iter().any(|p| {
                get(p, "text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| has_prompt(Some(t), prompt))
            }),
            _ => false,
        })
}

fn append_to_responses_message(msg: &mut Value, prompt: &str) {
    if !msg.is_object() {
        return;
    }
    match get_mut(msg, "content") {
        Some(Value::String(c)) => {
            let next = dedup_string_append(c, prompt);
            if next == *c {
                return;
            }
            if let Some(slot) = get_mut(msg, "content") {
                *slot = Value::String(next);
            }
        }
        Some(Value::Array(c)) => {
            if c.iter()
                .any(|b| get(b, "text").and_then(Value::as_str) == Some(prompt))
            {
                return;
            }
            c.push(json!({ "type": RESPONSES_ITEM_INPUT_TEXT, "text": prompt }));
        }
        _ => {
            if let Some(slot) = get_mut(msg, "content") {
                *slot = json!([{ "type": RESPONSES_ITEM_INPUT_TEXT, "text": prompt }]);
            }
        }
    }
}

// ---- Claude ----------------------------------------------------------------
fn inject_claude_system(body: &mut Value, prompt: &str) {
    match get(body, "system") {
        Some(Value::String(sys)) => {
            if has_prompt(Some(sys), prompt) {
                return;
            }
            let next = if sys.is_empty() {
                prompt.to_string()
            } else {
                format!("{sys}{SEP}{prompt}")
            };
            if let Some(slot) = get_mut(body, "system") {
                *slot = Value::String(next);
            }
        }
        Some(Value::Array(sys)) => {
            if sys
                .iter()
                .any(|b| get(b, "text").and_then(Value::as_str) == Some(prompt))
            {
                return;
            }
            let block = json!({ "type": CLAUDE_BLOCK_TEXT, "text": prompt });
            // Insert before the LAST cache_control block, else append. Scanned
            // from the end, so the first `cache_control` found wins.
            let last_cache_idx = sys
                .iter()
                .rposition(|b| get(b, "cache_control").is_some_and(js_truthy));
            if let Some(Value::Array(sys)) = get_mut(body, "system") {
                match last_cache_idx {
                    Some(i) => sys.insert(i, block),
                    None => sys.push(block),
                }
            }
        }
        // absent or null → write a plain string (`get_mut` returns None when the
        // key is absent, so the insert goes through the map directly).
        _ => {
            if let Some(map) = body.as_object_mut() {
                map.insert("system".into(), Value::String(prompt.to_string()));
            }
        }
    }
}

// ---- Gemini ----------------------------------------------------------------
fn inject_gemini_system(body: &mut Value, prompt: &str) {
    // Antigravity wraps the Gemini shape in `body.request`.
    let target_is_request = get(body, "request").is_some_and(Value::is_object);
    let target: &mut Value = if target_is_request {
        get_mut(body, "request").expect("checked above")
    } else {
        body
    };

    // `hasOwnProperty("system_instruction")` — presence, not truthiness.
    let key = if target
        .as_object()
        .is_some_and(|o| o.contains_key("system_instruction"))
    {
        "system_instruction"
    } else {
        "systemInstruction"
    };

    let parts_state = match get(target, key) {
        Some(sys @ Value::Object(_)) => match get(sys, "parts") {
            Some(parts @ Value::Array(_)) => Some(parts.clone()),
            _ => None,
        },
        _ => None,
    };

    if let Some(Value::Array(parts)) = parts_state {
        if parts
            .iter()
            .any(|p| get(p, "text").and_then(Value::as_str) == Some(prompt))
        {
            return;
        }
        if let Some(sys) = get_mut(target, key) {
            if let Some(Value::Array(parts)) = get_mut(sys, "parts") {
                parts.push(json!({ "text": prompt }));
            }
        }
        return;
    }

    if let Some(map) = target.as_object_mut() {
        map.insert(key.into(), json!({ "parts": [{ "text": prompt }] }));
    }
}

// ---- Kiro ------------------------------------------------------------------
/// The prompt goes into the first user turn's content. A top-level
/// `systemPrompt` is deliberately **not** written: kiro.dev answers any body
/// carrying that field with `400 Improperly formed request`, and the translator
/// stopped emitting it in v0.5.59 while this injector kept adding it back.
fn inject_kiro_system(body: &mut Value, prompt: &str) {
    let Some(cs) = get_mut(body, "conversationState") else {
        return;
    };

    let history_idx = get(cs, "history").and_then(Value::as_array).and_then(|h| {
        h.iter()
            .position(|item| get(item, "userInputMessage").is_some_and(|v| !v.is_null()))
    });

    let target: &mut Value = match history_idx {
        Some(i) => {
            let Some(Value::Array(h)) = get_mut(cs, "history") else {
                return;
            };
            get_mut(&mut h[i], "userInputMessage").expect("checked above")
        }
        None => {
            let Some(current) = get_mut(cs, "currentMessage") else {
                return;
            };
            match get_mut(current, "userInputMessage") {
                Some(m) if !m.is_null() => m,
                _ => return,
            }
        }
    };

    let content = get(target, "content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let next = dedup_string_append(&content, prompt);
    if next == content {
        return;
    }
    if let Some(slot) = get_mut(target, "content") {
        *slot = Value::String(next);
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

// ---------------------------------------------------------------------------
// The three wrappers
// ---------------------------------------------------------------------------

pub mod prompts_generated;
pub mod rea_allow;

/// `CAVEMAN_PROMPTS[level]` — an unknown level yields `None`, matching JS where
/// the lookup is `undefined` and `injectSystemPrompt` then no-ops on `!prompt`.
fn prompt_for<'a>(table: &'a [(&str, &str)], level: Option<&str>) -> Option<&'a str> {
    let level = level?;
    table.iter().find(|(k, _)| *k == level).map(|(_, v)| *v)
}

/// `injectCaveman(body, format, level)`.
pub fn inject_caveman(body: &mut Value, format: &str, level: Option<&str>) {
    if let Some(prompt) = prompt_for(&prompts_generated::CAVEMAN_PROMPTS, level) {
        inject_system_prompt(body, format, prompt);
    }
}

/// `injectPonytail(body, format, level)`.
pub fn inject_ponytail(body: &mut Value, format: &str, level: Option<&str>) {
    if let Some(prompt) = prompt_for(&prompts_generated::PONYTAIL_PROMPTS, level) {
        inject_system_prompt(body, format, prompt);
    }
}

/// `injectCustomPrompt(body, format, text)` — returns whether it injected.
pub fn inject_custom_prompt(body: &mut Value, format: &str, text: Option<&str>) -> bool {
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return false;
    };
    inject_system_prompt(body, format, text);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "TESTSYS";

    #[test]
    fn instructions_string_is_appended_and_deduped() {
        let mut body = json!({ "instructions": "base" });
        inject_system_prompt(&mut body, "openai-responses", P);
        assert_eq!(body["instructions"], json!("base\n\nTESTSYS"));
        // Idempotent: a second call changes nothing.
        inject_system_prompt(&mut body, "openai-responses", P);
        assert_eq!(body["instructions"], json!("base\n\nTESTSYS"));
    }

    #[test]
    fn there_is_no_partial_substring_dedup() {
        let mut body = json!({ "instructions": "prefix TESTSYS suffix" });
        inject_system_prompt(&mut body, "openai-responses", P);
        assert_eq!(
            body["instructions"],
            json!("prefix TESTSYS suffix\n\nTESTSYS")
        );
    }

    #[test]
    fn an_empty_instructions_string_is_replaced_not_prefixed() {
        let mut body = json!({ "instructions": "" });
        inject_system_prompt(&mut body, "openai-responses", P);
        assert_eq!(body["instructions"], json!("TESTSYS"));
    }

    #[test]
    fn chat_appends_to_the_first_system_or_developer_message() {
        let mut body = json!({ "messages": [
            { "role": "user", "content": "q" },
            { "role": "developer", "content": "dev" },
            { "role": "system", "content": "sys" },
        ]});
        inject_system_prompt(&mut body, "openai", P);
        assert_eq!(body["messages"][1]["content"], json!("dev\n\nTESTSYS"));
        assert_eq!(body["messages"][2]["content"], json!("sys"));
    }

    #[test]
    fn chat_inserts_a_system_message_at_index_zero_when_none_exists() {
        let mut body = json!({ "messages": [{ "role": "user", "content": "q" }] });
        inject_system_prompt(&mut body, "openai", P);
        assert_eq!(
            body["messages"][0],
            json!({ "role": "system", "content": P })
        );
    }

    #[test]
    fn chat_array_content_gets_a_text_block() {
        let mut body = json!({ "messages": [{ "role": "system", "content": [] }] });
        inject_system_prompt(&mut body, "openai", P);
        assert_eq!(
            body["messages"][0]["content"],
            json!([{ "type": "text", "text": P }])
        );
    }

    #[test]
    fn responses_input_is_dispatched_by_shape() {
        let mut body = json!({ "input": [{ "type": "message", "role": "user", "content": "q" }] });
        inject_system_prompt(&mut body, "openai-responses", P);
        assert_eq!(
            body["input"][0],
            json!({ "type": "message", "role": "system",
                    "content": [{ "type": "input_text", "text": P }] })
        );
    }

    #[test]
    fn a_string_input_is_left_untouched() {
        let mut body = json!({ "input": "hello" });
        inject_system_prompt(&mut body, "openai-responses", P);
        assert_eq!(body, json!({ "input": "hello" }));
    }

    #[test]
    fn claude_string_system_is_appended() {
        let mut body = json!({ "system": "base" });
        inject_system_prompt(&mut body, CLAUDE, P);
        assert_eq!(body["system"], json!("base\n\nTESTSYS"));
    }

    #[test]
    fn claude_block_system_inserts_before_the_last_cache_control() {
        let mut body = json!({ "system": [
            { "type": "text", "text": "a", "cache_control": { "type": "ephemeral" } },
            { "type": "text", "text": "b" },
            { "type": "text", "text": "c", "cache_control": { "type": "ephemeral" } },
        ]});
        inject_system_prompt(&mut body, CLAUDE, P);
        let sys = body["system"].as_array().expect("array");
        assert_eq!(sys.len(), 4);
        assert_eq!(sys[2], json!({ "type": "text", "text": P }));
    }

    #[test]
    fn claude_without_cache_control_appends() {
        let mut body = json!({ "system": [{ "type": "text", "text": "a" }] });
        inject_system_prompt(&mut body, CLAUDE, P);
        assert_eq!(body["system"][1], json!({ "type": "text", "text": P }));
    }

    #[test]
    fn claude_absent_system_becomes_a_plain_string() {
        let mut body = json!({});
        inject_system_prompt(&mut body, CLAUDE, P);
        assert_eq!(body["system"], json!("TESTSYS"));
        let mut null_sys = json!({ "system": null });
        inject_system_prompt(&mut null_sys, CLAUDE, P);
        assert_eq!(null_sys["system"], json!("TESTSYS"));
    }

    #[test]
    fn gemini_uses_the_key_that_is_present() {
        let mut snake = json!({ "system_instruction": { "parts": [{ "text": "a" }] } });
        inject_system_prompt(&mut snake, GEMINI, P);
        assert_eq!(
            snake["system_instruction"]["parts"][1],
            json!({ "text": P })
        );

        let mut camel = json!({});
        inject_system_prompt(&mut camel, GEMINI, P);
        assert_eq!(
            camel["systemInstruction"],
            json!({ "parts": [{ "text": P }] })
        );
    }

    #[test]
    fn gemini_targets_the_antigravity_request_wrapper() {
        let mut body = json!({ "request": {} });
        inject_system_prompt(&mut body, ANTIGRAVITY, P);
        assert_eq!(
            body["request"]["systemInstruction"],
            json!({ "parts": [{ "text": P }] })
        );
        assert!(body.get("systemInstruction").is_none());
    }

    #[test]
    fn kiro_targets_the_first_user_turn() {
        let mut body = json!({ "conversationState": {
            "history": [{ "assistantResponseMessage": { "content": "a" } },
                        { "userInputMessage": { "content": "u1" } },
                        { "userInputMessage": { "content": "u2" } }],
            "currentMessage": { "userInputMessage": { "content": "cur" } },
        }});
        inject_system_prompt(&mut body, "kiro", P);
        assert_eq!(
            body["conversationState"]["history"][1]["userInputMessage"]["content"],
            json!("u1\n\nTESTSYS")
        );
        assert_eq!(
            body["conversationState"]["history"][2]["userInputMessage"]["content"],
            json!("u2")
        );
        // No top-level `systemPrompt` may appear.
        assert!(body.get("systemPrompt").is_none());
    }

    #[test]
    fn kiro_falls_back_to_the_current_turn() {
        let mut body = json!({ "conversationState": {
            "currentMessage": { "userInputMessage": { "content": "cur" } },
        }});
        inject_system_prompt(&mut body, "kiro", P);
        assert_eq!(
            body["conversationState"]["currentMessage"]["userInputMessage"]["content"],
            json!("cur\n\nTESTSYS")
        );
    }

    #[test]
    fn a_prompt_without_a_host_turn_is_a_noop() {
        let mut body = json!({ "conversationState": {} });
        inject_system_prompt(&mut body, "kiro", P);
        assert_eq!(body, json!({ "conversationState": {} }));
    }

    #[test]
    fn an_empty_prompt_or_non_object_body_is_a_noop() {
        let mut body = json!({ "instructions": "x" });
        inject_system_prompt(&mut body, "openai", "");
        assert_eq!(body["instructions"], json!("x"));
        let mut not_object = json!("str");
        inject_system_prompt(&mut not_object, "openai", P);
        assert_eq!(not_object, json!("str"));
    }

    #[test]
    fn inject_custom_prompt_requires_non_blank_text() {
        let mut body = json!({ "instructions": "x" });
        assert!(!inject_custom_prompt(&mut body, "openai", None));
        assert!(!inject_custom_prompt(&mut body, "openai", Some("   ")));
        assert!(inject_custom_prompt(&mut body, "openai", Some("  hi  ")));
        // The text is injected verbatim, whitespace included.
        assert_eq!(body["instructions"], json!("x\n\n  hi  "));
    }
}
