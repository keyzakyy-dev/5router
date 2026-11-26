//! Port of the **RAM half** of `open-sse/services/thoughtSignatureStore.js`
//! (ADR-069).
//!
//! | JS | Rust |
//! |---|---|
//! | `signatureFamily(model)` | [`signature_family`] |
//! | `getGeminiThoughtSignatureSync(id, sessionId, model)` | [`MemorySignatures::get_sync`] |
//! | `setGeminiThoughtSignature(...)`'s memory write | [`MemorySignatures::set`] |
//! | `pruneMemoryExpired()` | [`MemorySignatures::prune_expired`] |
//!
//! **Not ported:** the SQLite half (`signatureKv`, `makeKv`, the async
//! `getGeminiThoughtSignature`, `maybePrunePersisted`). That is the Fase 2 DB
//! layer; the synchronous lookup the sync translators actually call
//! (`getGeminiThoughtSignatureSync`) never touches it, so the translator path is
//! fully served without a database.
//!
//! The store is a value the caller owns and the clock is injected, matching
//! `session_manager` (ADR-060) and `kiro_session_replay` (ADR-062).

/// `MEMORY_TTL_MS` — one hour.
pub const MEMORY_TTL_MS: i64 = 60 * 60 * 1000;
/// `MAX_SIGNATURES` — the memory cap.
pub const MAX_SIGNATURES: usize = 2000;

/// `signatureFamily(model)`.
///
/// `null` for a non-string or empty model; `"claude"`/`"gemini"` by substring;
/// otherwise the lowercased model id itself.
pub fn signature_family(model: &serde_json::Value) -> Option<String> {
    let m = match model {
        serde_json::Value::String(s) => s.to_lowercase(),
        _ => String::new(),
    };
    if m.is_empty() {
        return None;
    }
    if m.contains("claude") {
        return Some("claude".into());
    }
    if m.contains("gemini") {
        return Some("gemini".into());
    }
    Some(m)
}

/// One stored signature.
#[derive(Debug, Clone, PartialEq)]
pub struct SignatureEntry {
    pub signature: String,
    /// `null` for entries stored before families were recorded; compatible with
    /// every model.
    pub family: Option<String>,
    pub expires_at: i64,
}

/// `isCompatible(entry, family)`.
fn is_compatible(entry: &SignatureEntry, family: Option<&str>) -> bool {
    match (&entry.family, family) {
        (None, _) | (_, None) => true,
        (Some(a), Some(b)) => a == b,
    }
}

/// `memorySignatures`, owned by the caller, in insertion order (the cap evicts
/// the oldest **insertion**, exactly like `Map.keys().next()`).
#[derive(Debug, Default, Clone)]
pub struct MemorySignatures {
    entries: Vec<(String, SignatureEntry)>,
}

impl MemorySignatures {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// `pruneMemoryExpired()` — drops expired entries, then trims to the cap
    /// oldest-first.
    pub fn prune_expired(&mut self, now_ms: i64) {
        self.entries.retain(|(_, v)| v.expires_at > now_ms);
        while self.entries.len() > MAX_SIGNATURES {
            self.entries.remove(0);
        }
    }

    /// The memory write inside `setGeminiThoughtSignature(...)`.
    ///
    /// `keys` is the caller's list (the source writes the plain id and, when a
    /// session id is present, `"{sessionId}:{toolCallId}"` as well).
    pub fn set(&mut self, key: &str, signature: &str, family: Option<&str>, now_ms: i64) {
        let entry = SignatureEntry {
            signature: signature.to_string(),
            family: family.map(str::to_string),
            expires_at: now_ms + MEMORY_TTL_MS,
        };
        match self.entries.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = entry,
            None => self.entries.push((key.to_string(), entry)),
        }
    }

    /// `getGeminiThoughtSignatureSync(toolCallId, sessionId, model)`.
    ///
    /// Returns `None` for a non-string/empty id, an expired entry, or a family
    /// mismatch. The session-scoped key is tried first.
    pub fn get_sync(
        &mut self,
        tool_call_id: &serde_json::Value,
        session_id: Option<&serde_json::Value>,
        model: Option<&serde_json::Value>,
        now_ms: i64,
    ) -> Option<String> {
        let id = tool_call_id.as_str()?;
        if id.is_empty() {
            return None;
        }
        let family = model.map(signature_family).unwrap_or(None);
        let family = family.as_deref();
        // The source prunes on every lookup.
        self.prune_expired(now_ms);

        if let Some(session) = session_id.and_then(|s| s.as_str()) {
            let session_key = format!("{session}:{id}");
            if let Some((_, entry)) = self.entries.iter().find(|(k, _)| *k == session_key) {
                if entry.expires_at > now_ms && is_compatible(entry, family) {
                    return Some(entry.signature.clone());
                }
            }
        }

        self.entries
            .iter()
            .find(|(k, _)| k == id)
            .filter(|(_, entry)| entry.expires_at > now_ms && is_compatible(entry, family))
            .map(|(_, entry)| entry.signature.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_700_000_000_000;

    #[test]
    fn family_buckets_are_substring_based() {
        assert_eq!(
            signature_family(&json!("claude-opus-4.6")).as_deref(),
            Some("claude")
        );
        assert_eq!(
            signature_family(&json!("gemini-3-pro")).as_deref(),
            Some("gemini")
        );
        assert_eq!(
            signature_family(&json!("GEMINI-4")).as_deref(),
            Some("gemini")
        );
        assert_eq!(
            signature_family(&json!("other-model")).as_deref(),
            Some("other-model")
        );
        assert_eq!(signature_family(&json!("")), None);
        assert_eq!(signature_family(&json!(5)), None);
    }

    #[test]
    fn session_key_is_preferred_over_the_plain_id() {
        let mut store = MemorySignatures::new();
        store.set("t1", "plain", Some("gemini"), NOW);
        store.set("s1:t1", "session", Some("gemini"), NOW);
        assert_eq!(
            store.get_sync(
                &json!("t1"),
                Some(&json!("s1")),
                Some(&json!("gemini-3")),
                NOW
            ),
            Some("session".to_string())
        );
        assert_eq!(
            store.get_sync(&json!("t1"), None, Some(&json!("gemini-3")), NOW),
            Some("plain".to_string())
        );
    }

    #[test]
    fn family_mismatch_and_expiry_both_miss() {
        let mut store = MemorySignatures::new();
        store.set("t1", "sig", Some("claude"), NOW);
        assert_eq!(
            store.get_sync(&json!("t1"), None, Some(&json!("gemini-3")), NOW),
            None,
            "a claude signature must not serve a gemini call"
        );
        store.set("t1", "sig", Some("gemini"), NOW);
        assert_eq!(
            store.get_sync(
                &json!("t1"),
                None,
                Some(&json!("gemini-3")),
                NOW + MEMORY_TTL_MS
            ),
            None,
            "`expiresAt > now` is strict"
        );
    }

    #[test]
    fn entries_without_a_family_serve_every_model() {
        let mut store = MemorySignatures::new();
        store.set("t1", "sig", None, NOW);
        assert_eq!(
            store.get_sync(&json!("t1"), None, Some(&json!("claude-x")), NOW),
            Some("sig".to_string())
        );
    }

    #[test]
    fn cap_evicts_the_oldest_insertion() {
        let mut store = MemorySignatures::new();
        for i in 0..(MAX_SIGNATURES + 1) {
            store.set(&format!("t{i}"), "s", None, NOW);
        }
        store.prune_expired(NOW);
        assert_eq!(store.len(), MAX_SIGNATURES);
        assert_eq!(store.get_sync(&json!("t0"), None, None, NOW), None);
        assert!(store
            .get_sync(&json!(format!("t{MAX_SIGNATURES}")), None, None, NOW)
            .is_some());
    }

    #[test]
    fn non_string_ids_miss_without_touching_the_store() {
        let mut store = MemorySignatures::new();
        store.set("t1", "sig", None, NOW);
        assert_eq!(store.get_sync(&json!(5), None, None, NOW), None);
        assert_eq!(store.get_sync(&json!(""), None, None, NOW), None);
        assert_eq!(store.len(), 1);
    }
}
