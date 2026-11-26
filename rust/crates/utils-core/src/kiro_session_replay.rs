//! Port of `open-sse/utils/kiroSessionReplay.js` (ADR-062).
//!
//! Kiro caches on a byte-stable prefix. To keep the cache warm across turns the
//! first user message (`msg0`) of a conversation is frozen and **replayed**
//! verbatim as the first history user, while volatile current-time context is
//! injected only into the current turn.
//!
//! | JS | Rust |
//! |---|---|
//! | `applyKiroSessionReplay({...})` | [`KiroSessionStore::apply`] |
//! | `clearKiroSessionReplayStore()` | [`KiroSessionStore::clear`] |
//! | `setInterval(...).unref()` cleanup | [`KiroSessionStore::sweep_expired`] |
//!
//! The store is a value the caller owns, and the clock is injected — same shape
//! as `session_manager` (ADR-060). `Date.now()` only feeds `lastUsed`, which is
//! never part of the returned conversation.

use serde_json::{Map, Value};

/// `MAX_SESSION_STARTS`.
const MAX_SESSION_STARTS: usize = 5000;
/// `MEMORY_CONFIG.sessionTtlMs` — see `session_manager::SESSION_TTL_MS`.
pub const SESSION_TTL_MS: i64 = 2 * 60 * 60 * 1000;

/// One frozen session start.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionStart {
    pub session_start: Value,
    pub model_id: String,
    pub system_prompt: String,
    pub last_used: i64,
}

/// `applyKiroSessionReplay` arguments (`undefined` → `None`).
#[derive(Debug, Clone, Default)]
pub struct KiroReplayInput<'a> {
    pub conversation_id: Option<&'a str>,
    pub connection_id: Option<&'a str>,
    pub model_id: Option<&'a str>,
    pub system_prompt: &'a str,
    pub content_prefix: &'a str,
    pub current_content_prefix: &'a str,
    pub history: Vec<Value>,
    pub current_message: Option<Value>,
}

/// `{ history, currentMessage, replayed }`.
#[derive(Debug, Clone, PartialEq)]
pub struct KiroReplayOutput {
    pub history: Vec<Value>,
    pub current_message: Value,
    pub replayed: bool,
}

/// `sessionStartStore`, owned by the caller.
#[derive(Debug, Default, Clone)]
pub struct KiroSessionStore {
    entries: Vec<(String, SessionStart)>,
}

/// `clone(value)` — `value == null ? value : JSON.parse(JSON.stringify(value))`.
///
/// `None` is `undefined`; `Some(Null)` is `null`. Both come back as `None` here
/// because the callers immediately apply `|| { userInputMessage: { content: "" } }`
/// or `|| []` to a falsy result, so the distinction is not observable.
fn clone_nullish(value: Option<&Value>) -> Option<Value> {
    match value {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.clone()),
    }
}

/// `sessionKey(connectionId, conversationId)`.
fn session_key(connection_id: Option<&str>, conversation_id: Option<&str>) -> String {
    format!(
        "{}:{}",
        connection_id.unwrap_or(""),
        conversation_id.unwrap_or("")
    )
}

/// `ensureUserMessageModelId(message, modelId)` — sets `modelId` when the user
/// message has none and a model id was supplied.
fn ensure_user_message_model_id(message: &mut Value, model_id: Option<&str>) {
    let Some(model_id) = model_id.filter(|m| !m.is_empty()) else {
        return;
    };
    let Some(obj) = message.as_object_mut() else {
        return;
    };
    let Some(Value::Object(user_obj)) = obj.get_mut("userInputMessage") else {
        return;
    };
    if user_obj.get("modelId").is_none_or(|v| !js_truthy(v)) {
        user_obj.insert("modelId".into(), Value::String(model_id.to_string()));
    }
}

/// `ensureHistoryModelIds(history, modelId)`.
fn ensure_history_model_ids(history: &mut [Value], model_id: Option<&str>) {
    for item in history.iter_mut() {
        ensure_user_message_model_id(item, model_id);
    }
}

/// `prefixUserMessage(message, contentPrefix, modelId)`.
///
/// A falsy `contentPrefix` skips the join, and the prefix is separated by a
/// blank line only when there is existing content. A cloned message **without**
/// a `userInputMessage` object gets one with `content: ""`.
fn prefix_user_message(
    message: Option<&Value>,
    content_prefix: &str,
    model_id: Option<&str>,
) -> Value {
    let mut out = match clone_nullish(message) {
        Some(v @ Value::Object(_)) => v,
        // `clone(message) || { userInputMessage: { content: "" } }` — a non-object
        // truthy message would then fail the `.userInputMessage` write; the
        // source's only callers pass objects or `undefined`.
        _ => {
            let mut m = Map::new();
            m.insert(
                "userInputMessage".into(),
                user_input_message_with_content(""),
            );
            Value::Object(m)
        }
    };

    {
        let obj = out.as_object_mut().expect("object above");
        let has_user = matches!(obj.get("userInputMessage"), Some(Value::Object(_)));
        if !has_user {
            obj.insert(
                "userInputMessage".into(),
                user_input_message_with_content(""),
            );
        }
    }
    ensure_user_message_model_id(&mut out, model_id);

    if !content_prefix.is_empty() {
        let obj = out.as_object_mut().expect("object above");
        let user = obj
            .get_mut("userInputMessage")
            .and_then(Value::as_object_mut)
            .expect("inserted above");
        let content = user
            .get("content")
            .map(js_number_core::js_string)
            .unwrap_or_default();
        let joined = if content.is_empty() {
            content_prefix.to_string()
        } else {
            format!("{content_prefix}\n\n{content}")
        };
        user.insert("content".into(), Value::String(joined));
    }
    out
}

/// `{ content: "" }`.
fn user_input_message_with_content(content: &str) -> Value {
    let mut m = Map::new();
    m.insert("content".into(), Value::String(content.to_string()));
    Value::Object(m)
}

/// `findFirstUserIndex(history)` — the first element with a `userInputMessage`,
/// or `None` (`-1`).
fn find_first_user_index(history: &[Value]) -> Option<usize> {
    history
        .iter()
        .position(|item| item.get("userInputMessage").is_some_and(js_truthy))
}

/// `hasToolResults(message)` — a non-empty `userInputMessageContext.toolResults`.
fn has_tool_results(message: &Value) -> bool {
    message
        .get("userInputMessage")
        .and_then(|u| u.get("userInputMessageContext"))
        .and_then(|c| c.get("toolResults"))
        .and_then(Value::as_array)
        .is_some_and(|r| !r.is_empty())
}

/// `canReplaceSessionStart(history, firstUserIndex)`.
fn can_replace_session_start(history: &[Value], first_user_index: Option<usize>) -> bool {
    first_user_index == Some(0) && !has_tool_results(&history[0])
}

/// JS truthiness (`if (x)`). Local copy, per ADR-008 rule 1.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

impl KiroSessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// `clearKiroSessionReplayStore()`.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// The TTL sweep the source runs on a `setInterval`.
    pub fn sweep_expired(&mut self, now_ms: i64) {
        self.entries
            .retain(|(_, e)| now_ms - e.last_used <= SESSION_TTL_MS);
    }

    fn get(&self, key: &str) -> Option<&SessionStart> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// `rememberSessionStart(key, entry)` — evicts the oldest insertion at the cap.
    fn remember(&mut self, key: String, entry: SessionStart) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = entry;
            return;
        }
        if self.entries.len() >= MAX_SESSION_STARTS {
            self.entries.remove(0);
        }
        self.entries.push((key, entry));
    }

    fn touch(&mut self, key: &str, now_ms: i64) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| k == key) {
            slot.1.last_used = now_ms;
        }
    }

    /// `applyKiroSessionReplay({...})`.
    ///
    /// A replay happens only when the conversation was seen before **and** both
    /// the model id and system prompt still match; otherwise `msg0` is re-frozen
    /// from this turn's history and reported as `replayed: false`.
    pub fn apply(&mut self, input: &KiroReplayInput, now_ms: i64) -> KiroReplayOutput {
        let key = session_key(input.connection_id, input.conversation_id);
        let existing = input
            .conversation_id
            .filter(|c| !c.is_empty())
            .and_then(|_| self.get(&key).cloned());

        let mut base_history = input.history.clone();
        let base_current = clone_nullish(input.current_message.as_ref()).unwrap_or_else(|| {
            let mut m = Map::new();
            m.insert(
                "userInputMessage".into(),
                user_input_message_with_content(""),
            );
            Value::Object(m)
        });

        if let Some(existing) = existing.filter(|e| {
            Some(e.model_id.as_str()) == input.model_id && e.system_prompt == input.system_prompt
        }) {
            self.touch(&key, now_ms);
            let first_user_index = find_first_user_index(&base_history);
            let mut session_start = existing.session_start.clone();
            ensure_user_message_model_id(&mut session_start, input.model_id);
            match first_user_index {
                Some(0) if can_replace_session_start(&base_history, first_user_index) => {
                    base_history[0] = session_start;
                }
                _ => {
                    base_history.insert(0, session_start);
                    if base_history.len() == 1 {
                        let mut m = Map::new();
                        let mut inner = Map::new();
                        inner.insert("content".into(), Value::String("...".into()));
                        m.insert("assistantResponseMessage".into(), Value::Object(inner));
                        base_history.push(Value::Object(m));
                    }
                }
            }
            ensure_history_model_ids(&mut base_history, input.model_id);
            return KiroReplayOutput {
                history: base_history,
                current_message: prefix_user_message(
                    Some(&base_current),
                    input.current_content_prefix,
                    input.model_id,
                ),
                replayed: true,
            };
        }

        let first_user_index = find_first_user_index(&base_history);
        let current_prefixed = prefix_user_message(
            Some(&base_current),
            input.current_content_prefix,
            input.model_id,
        );

        let (session_start, next_current);
        if can_replace_session_start(&base_history, first_user_index) {
            let idx = first_user_index.expect("checked");
            session_start = prefix_user_message(
                Some(&base_history[idx]),
                input.content_prefix,
                input.model_id,
            );
            base_history[idx] = session_start.clone();
            next_current = current_prefixed;
        } else if first_user_index.is_some() {
            let mut m = Map::new();
            let mut inner = Map::new();
            inner.insert("content".into(), Value::String(String::new()));
            if let Some(model_id) = input.model_id.filter(|m| !m.is_empty()) {
                inner.insert("modelId".into(), Value::String(model_id.to_string()));
            }
            m.insert("userInputMessage".into(), Value::Object(inner));
            session_start = prefix_user_message(
                Some(&Value::Object(m)),
                input.content_prefix,
                input.model_id,
            );
            base_history.insert(0, session_start.clone());
            next_current = current_prefixed;
        } else {
            session_start =
                prefix_user_message(Some(&base_current), input.content_prefix, input.model_id);
            next_current = session_start.clone();
        }

        if input.conversation_id.is_some_and(|c| !c.is_empty()) {
            self.remember(
                key,
                SessionStart {
                    session_start: session_start.clone(),
                    model_id: input.model_id.unwrap_or("").to_string(),
                    system_prompt: input.system_prompt.to_string(),
                    last_used: now_ms,
                },
            );
        }

        ensure_history_model_ids(&mut base_history, input.model_id);
        KiroReplayOutput {
            history: base_history,
            current_message: next_current,
            replayed: false,
        }
    }

    /// Number of remembered session starts, for tests and diagnostics.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input<'a>(history: Vec<Value>, current: Value) -> KiroReplayInput<'a> {
        KiroReplayInput {
            conversation_id: Some("conv"),
            connection_id: Some("conn"),
            model_id: Some("m1"),
            system_prompt: "sys",
            content_prefix: "TIME",
            current_content_prefix: "NOW",
            history,
            current_message: Some(current),
        }
    }

    #[test]
    fn first_turn_freezes_msg0_in_place() {
        let mut store = KiroSessionStore::new();
        let out = store.apply(
            &input(
                vec![
                    json!({"userInputMessage": {"content": "hi"}}),
                    json!({"assistantResponseMessage": {"content": "ok"}}),
                ],
                json!({"userInputMessage": {"content": "next"}}),
            ),
            1,
        );
        assert!(!out.replayed);
        assert_eq!(
            out.history[0]["userInputMessage"]["content"],
            json!("TIME\n\nhi")
        );
        assert_eq!(out.history[0]["userInputMessage"]["modelId"], json!("m1"));
        assert_eq!(
            out.current_message["userInputMessage"]["content"],
            json!("NOW\n\nnext")
        );
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn second_turn_replays_the_frozen_start() {
        let mut store = KiroSessionStore::new();
        store.apply(
            &input(
                vec![json!({"userInputMessage": {"content": "hi"}})],
                json!({"userInputMessage": {"content": "next"}}),
            ),
            1,
        );
        // The client now sends a different msg0; the frozen one must win.
        let out = store.apply(
            &input(
                vec![
                    json!({"userInputMessage": {"content": "changed"}}),
                    json!({"assistantResponseMessage": {"content": "a"}}),
                ],
                json!({"userInputMessage": {"content": "third"}}),
            ),
            2,
        );
        assert!(out.replayed);
        assert_eq!(
            out.history[0]["userInputMessage"]["content"],
            json!("TIME\n\nhi")
        );
        assert_eq!(
            out.current_message["userInputMessage"]["content"],
            json!("NOW\n\nthird")
        );
    }

    #[test]
    fn a_different_model_does_not_replay() {
        let mut store = KiroSessionStore::new();
        store.apply(
            &input(
                vec![json!({"userInputMessage": {"content": "hi"}})],
                json!({"userInputMessage": {"content": "n"}}),
            ),
            1,
        );
        let mut second = input(
            vec![json!({"userInputMessage": {"content": "hi"}})],
            json!({"userInputMessage": {"content": "n"}}),
        );
        second.model_id = Some("m2");
        assert!(!store.apply(&second, 2).replayed);
    }

    #[test]
    fn tool_results_at_index_0_force_an_inserted_start() {
        let mut store = KiroSessionStore::new();
        let history = vec![json!({"userInputMessage": {
            "content": "r",
            "userInputMessageContext": {"toolResults": [{"x": 1}]},
        }})];
        let out = store.apply(
            &input(history, json!({"userInputMessage": {"content": "n"}})),
            1,
        );
        // A new start was inserted at 0, the original tool-result turn moved to 1.
        assert_eq!(out.history.len(), 2);
        assert_eq!(out.history[0]["userInputMessage"]["content"], json!("TIME"));
        assert_eq!(out.history[1]["userInputMessage"]["content"], json!("r"));
    }

    #[test]
    fn empty_history_uses_the_current_message_as_the_start() {
        let mut store = KiroSessionStore::new();
        let out = store.apply(
            &input(vec![], json!({"userInputMessage": {"content": "solo"}})),
            1,
        );
        assert_eq!(out.history.len(), 0);
        // Both the frozen start and the current turn are the prefixed original.
        assert_eq!(
            out.current_message["userInputMessage"]["content"],
            json!("TIME\n\nsolo")
        );
    }

    #[test]
    fn empty_prefix_leaves_content_untouched() {
        let mut store = KiroSessionStore::new();
        let mut i = input(
            vec![json!({"userInputMessage": {"content": "hi"}})],
            json!({"userInputMessage": {"content": "n"}}),
        );
        i.content_prefix = "";
        let out = store.apply(&i, 1);
        assert_eq!(out.history[0]["userInputMessage"]["content"], json!("hi"));
    }

    #[test]
    fn a_missing_conversation_id_is_never_stored() {
        let mut store = KiroSessionStore::new();
        let mut i = input(
            vec![json!({"userInputMessage": {"content": "hi"}})],
            json!({"userInputMessage": {"content": "n"}}),
        );
        i.conversation_id = None;
        store.apply(&i, 1);
        assert!(store.is_empty());
    }

    #[test]
    fn ttl_sweep_drops_stale_starts() {
        let mut store = KiroSessionStore::new();
        store.apply(
            &input(
                vec![json!({"userInputMessage": {"content": "hi"}})],
                json!({"userInputMessage": {"content": "n"}}),
            ),
            0,
        );
        store.sweep_expired(SESSION_TTL_MS + 1);
        assert!(store.is_empty());
    }
}
