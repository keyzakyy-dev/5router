//! `open-sse/services/systemoneRouter.js` — the parts that need no network.
//!
//! `extractPromptState`, `buildChoiceCriteria`, `parseSystemOneRouteAnswer`,
//! `orderModelsByChoice`, and the sticky-session store with its two-hour TTL and
//! 5 000-entry ceiling.
//!
//! `resolveSmartChoice` (the actual router call) is **not** here: it posts to a
//! model through the chat path and therefore belongs to the server.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

pub const DEFAULT_SYSTEMONE_ROUTER_MODEL: &str = "oc/jev-1.13-free";
pub const DEFAULT_SYSTEMONE_TIMEOUT_MS: u64 = 8_000;
pub const MAX_STATE_CHARS: usize = 2000;
pub const MAX_STICKY_SESSIONS: usize = 5000;
pub const STICKY_SESSION_TTL_MS: i64 = 2 * 60 * 60 * 1000;

fn extract_text_from_content(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|part| match part {
                Value::String(s) => s.clone(),
                other => other
                    .get("type")
                    .and_then(Value::as_str)
                    .filter(|t| *t == "text")
                    .and_then(|_| other.get("text").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string(),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// `extractPromptState(body, maxChars)` — last user turn, trimmed and capped.
///
/// Truncation is by **UTF-16 code units** in the source (`String.prototype.slice`);
/// `js_utf16_slice` reproduces that so a split surrogate pair counts as two.
pub fn extract_prompt_state(body: &Value, max_chars: Option<usize>) -> String {
    let cap = max_chars.unwrap_or(MAX_STATE_CHARS);
    if !body.is_object() {
        return String::new();
    }

    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .or_else(|| body.get("input").and_then(Value::as_array));

    if let Some(messages) = messages {
        if !messages.is_empty() {
            for msg in messages.iter().rev() {
                let role = msg.get("role").and_then(Value::as_str);
                let ty = msg.get("type").and_then(Value::as_str);
                let content = msg.get("content").or_else(|| msg.get("text"));
                let candidate = role == Some("user")
                    || ty == Some("message")
                    || (role.is_none() && msg.get("content").is_some());
                if !candidate {
                    continue;
                }
                let text = extract_text_from_content(content.unwrap_or(&Value::Null));
                if !text.trim().is_empty() {
                    return utf16_slice(text.trim(), cap);
                }
            }
            let last = &messages[messages.len() - 1];
            let text = extract_text_from_content(
                last.get("content")
                    .or_else(|| last.get("text"))
                    .unwrap_or(&Value::Null),
            );
            if !text.is_empty() {
                return utf16_slice(text.trim(), cap);
            }
        }
    }

    for key in ["prompt", "input"] {
        if let Some(s) = body.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return utf16_slice(trimmed, cap);
            }
        }
    }

    String::new()
}

/// `String.prototype.slice(0, n)` on UTF-16 code units.
pub fn utf16_slice(s: &str, max_units: usize) -> String {
    let mut units = 0usize;
    let mut cut = s.len();
    for (idx, ch) in s.char_indices() {
        let w = ch.len_utf16();
        if units + w > max_units {
            cut = idx;
            break;
        }
        units += w;
    }
    s[..cut].to_string()
}

/// `buildChoiceCriteria(models)` — keys are the models, values `null`.
pub fn build_choice_criteria(models: &[Value]) -> Map<String, Value> {
    let mut criteria = Map::new();
    for m in models {
        if let Some(s) = m.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                criteria.insert(trimmed.to_string(), Value::Null);
            }
        }
    }
    criteria
}

/// `parseSystemOneRouteAnswer(json)` — `None` when the answer carries no route.
pub fn parse_system_one_route_answer(json: &Value) -> Option<Value> {
    if !json.is_object() {
        return None;
    }
    let route = json.get("answers")?.get("route")?;
    if !route.is_object() {
        return None;
    }
    let choice = route
        .get("choice")
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if choice.is_empty() {
        return None;
    }
    let confidence = route
        .get("confidence")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite())
        .map(Value::from)
        .unwrap_or(Value::Null);

    let probabilities = match route.get("probabilities") {
        Some(Value::Object(map)) => {
            let mut out = Map::new();
            for (k, v) in map {
                let num = match v {
                    Value::Number(n) => n.as_f64(),
                    other => other.as_str().and_then(|s| s.trim().parse::<f64>().ok()),
                };
                if let Some(n) = num.filter(|n| n.is_finite()) {
                    out.insert(k.clone(), Value::from(n));
                }
            }
            Value::Object(out)
        }
        _ => Value::Null,
    };

    Some(serde_json::json!({
        "choice": choice,
        "confidence": confidence,
        "probabilities": probabilities,
    }))
}

/// `orderModelsByChoice(models, choiceResult)` — choice first, rest by descending
/// probability, ties keeping their relative order.
pub fn order_models_by_choice(models: &[Value], choice_result: &Value) -> Vec<Value> {
    if models.len() <= 1 {
        return models.to_vec();
    }
    let Some(choice) = choice_result.get("choice").and_then(Value::as_str) else {
        return models.to_vec();
    };
    if !models.iter().any(|m| m.as_str() == Some(choice)) {
        return models.to_vec();
    }

    let mut others: Vec<(usize, Value)> = models
        .iter()
        .enumerate()
        .filter(|(_, m)| m.as_str() != Some(choice))
        .map(|(i, m)| (i, m.clone()))
        .collect();

    if let Some(probs) = choice_result.get("probabilities").filter(|p| p.is_object()) {
        let weight = |m: &Value| -> f64 {
            m.as_str()
                .and_then(|s| probs.get(s))
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        };
        // `pB - pA`, stable in modern engines: a plain stable sort on the negated
        // weight keeps insertion order for ties.
        others.sort_by(|a, b| {
            let pa = weight(&a.1);
            let pb = weight(&b.1);
            pb.partial_cmp(&pa).unwrap_or(std::cmp::Ordering::Equal)
        });
    }

    let mut out = vec![Value::String(choice.to_string())];
    out.extend(others.into_iter().map(|(_, m)| m));
    out
}

/// One sticky-session record.
#[derive(Debug, Clone, PartialEq)]
pub struct StickyEntry {
    pub model: String,
    pub last_used: i64,
}

/// `comboSessionModelStore` — `${comboName}:${sessionId}` → model, with TTL.
#[derive(Debug, Default, Clone)]
pub struct StickyComboStore {
    map: BTreeMap<String, StickyEntry>,
}

impl StickyComboStore {
    pub fn new() -> Self {
        StickyComboStore::default()
    }

    /// `getStickyComboModel(comboName, sessionId, models)`.
    ///
    /// Expired entries and entries whose model left the combo are dropped, and
    /// the lookup refreshes `lastUsed` on a hit.
    pub fn get(
        &mut self,
        combo_name: &str,
        session_id: Option<&str>,
        models: &[Value],
        now_ms: i64,
    ) -> Option<String> {
        let session_id = session_id?;
        if combo_name.is_empty() {
            return None;
        }
        let key = format!("{combo_name}:{session_id}");
        let entry = self.map.get(&key)?.clone();

        if now_ms - entry.last_used > STICKY_SESSION_TTL_MS {
            self.map.remove(&key);
            return None;
        }
        if !models
            .iter()
            .any(|m| m.as_str() == Some(entry.model.as_str()))
        {
            self.map.remove(&key);
            return None;
        }

        if let Some(e) = self.map.get_mut(&key) {
            e.last_used = now_ms;
        }
        Some(entry.model)
    }

    /// `setStickyComboModel(comboName, sessionId, model)`.
    pub fn set(&mut self, combo_name: &str, session_id: Option<&str>, model: &str, now_ms: i64) {
        let (Some(session_id), false, false) =
            (session_id, combo_name.is_empty(), model.is_empty())
        else {
            return;
        };
        self.prune(now_ms);
        self.map.insert(
            format!("{combo_name}:{session_id}"),
            StickyEntry {
                model: model.to_string(),
                last_used: now_ms,
            },
        );
    }

    /// `clearStickyComboSession(comboName, sessionId)` — no name clears
    /// everything, a name without a session clears that combo's sessions.
    pub fn clear(&mut self, combo_name: Option<&str>, session_id: Option<&str>) {
        let Some(name) = combo_name else {
            self.map.clear();
            return;
        };
        if name.is_empty() {
            self.map.clear();
            return;
        }
        if let Some(sid) = session_id {
            self.map.remove(&format!("{name}:{sid}"));
            return;
        }
        let prefix = format!("{name}:");
        self.map.retain(|k, _| !k.starts_with(&prefix));
    }

    /// `pruneStickyComboSessions()` — no-op below the ceiling; above it, drop
    /// expired entries then the oldest quarter.
    pub fn prune(&mut self, now_ms: i64) {
        if self.map.len() < MAX_STICKY_SESSIONS {
            return;
        }
        self.map
            .retain(|_, v| now_ms - v.last_used <= STICKY_SESSION_TTL_MS);

        if self.map.len() >= MAX_STICKY_SESSIONS {
            let mut entries: Vec<(String, i64)> = self
                .map
                .iter()
                .map(|(k, v)| (k.clone(), v.last_used))
                .collect();
            entries.sort_by_key(|(_, last)| *last);
            let drop_count = MAX_STICKY_SESSIONS / 4;
            for (key, _) in entries.into_iter().take(drop_count) {
                self.map.remove(&key);
            }
        }
    }

    /// `resetStickyComboStore()`.
    pub fn reset(&mut self) {
        self.map.clear();
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prompt_state_takes_the_last_user_turn() {
        let body = json!({"messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": "first"},
            {"role": "assistant", "content": "reply"},
            {"role": "user", "content": [{"type": "text", "text": " second "}]}
        ]});
        assert_eq!(extract_prompt_state(&body, None), "second");
    }

    #[test]
    fn prompt_state_falls_back_to_last_message() {
        let body = json!({"messages": [{"role": "assistant", "content": "only"}]});
        assert_eq!(extract_prompt_state(&body, None), "only");
    }

    #[test]
    fn prompt_state_reads_string_prompt() {
        let body = json!({"prompt": "  hello  "});
        assert_eq!(extract_prompt_state(&body, None), "hello");
    }

    #[test]
    fn prompt_state_caps_at_max_chars() {
        let body = json!({"prompt": "abcdefghij"});
        assert_eq!(extract_prompt_state(&body, Some(4)), "abcd");
        // UTF-16 units: an emoji is two units and must not be split.
        let body = json!({"prompt": "a😀b"});
        assert_eq!(extract_prompt_state(&body, Some(2)), "a");
    }

    #[test]
    fn route_answer_parses_choice_and_confidence() {
        let json = json!({"answers": {"route": {"choice": " a/b ", "confidence": 0.5, "probabilities": {"a/b": 1, "c/d": "0.25", "x": "no"}}}});
        let parsed = parse_system_one_route_answer(&json).unwrap();
        assert_eq!(parsed["choice"], "a/b");
        assert_eq!(parsed["confidence"], 0.5);
        assert_eq!(parsed["probabilities"]["c/d"], 0.25);
        assert!(parsed["probabilities"].get("x").is_none());
    }

    #[test]
    fn route_answer_without_choice_is_none() {
        assert!(
            parse_system_one_route_answer(&json!({"answers": {"route": {"confidence": 1}}}))
                .is_none()
        );
        assert!(parse_system_one_route_answer(&json!({"answers": {}})).is_none());
    }

    #[test]
    fn ordering_puts_choice_first_then_probability() {
        let models = vec![json!("a/b"), json!("c/d"), json!("e/f")];
        let result = json!({"choice": "e/f", "probabilities": {"a/b": 0.1, "c/d": 0.9}});
        assert_eq!(
            order_models_by_choice(&models, &result),
            vec![json!("e/f"), json!("c/d"), json!("a/b")]
        );
    }

    #[test]
    fn sticky_store_round_trips_with_ttl() {
        let models = vec![json!("a"), json!("b")];
        let mut store = StickyComboStore::new();
        store.set("combo", Some("s1"), "b", 1_000);
        assert_eq!(
            store.get("combo", Some("s1"), &models, 2_000),
            Some("b".to_string())
        );
        // Expired after the TTL — measured from the refresh the hit above did.
        let later = 2_000 + STICKY_SESSION_TTL_MS + 1;
        assert_eq!(store.get("combo", Some("s1"), &models, later), None);
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn sticky_store_drops_model_that_left_the_combo() {
        let mut store = StickyComboStore::new();
        store.set("combo", Some("s1"), "b", 0);
        assert_eq!(store.get("combo", Some("s1"), &[json!("a")], 10), None);
    }

    #[test]
    fn sticky_clear_scopes_by_combo() {
        let mut store = StickyComboStore::new();
        store.set("one", Some("s1"), "a", 0);
        store.set("two", Some("s1"), "a", 0);
        store.clear(Some("one"), None);
        assert_eq!(store.len(), 1);
        store.clear(None, None);
        assert!(store.is_empty());
    }
}
