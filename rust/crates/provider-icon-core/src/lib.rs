//! Port of `src/shared/utils/providerIcon.js`.
//!
//! Icon-path resolution for the dashboard's brand marks under `/providers/`.
//! Three exports, all small; the only state is a session-scoped set of ids whose
//! icon 404'd, so one miss never re-requests the image on every mount.
//!
//! # Why the failure set is not global
//!
//! The source keeps `failedIds` at module scope — one set per JS module instance,
//! i.e. per page session. A Rust process outlives a page session, so a plain
//! global would remember a miss forever and a provider icon that appeared after a
//! build would never be tried again. [`IconResolver`] carries the set, so callers
//! scope it exactly like the module instance they replace (a request or a
//! connection), and the semantics match.
//!
//! # Quirks reproduced
//!
//! * Ids are trimmed **then** lowercased — `" Claude "` resolves via `claude`.
//! * A non-string, empty or whitespace-only id resolves to `""` / `None`.
//! * `markProviderIconMissing` records the **raw** normalised id *and* its alias,
//!   while a lookup first checks the id and then the alias. So marking `"x"`
//!   where `x` aliases `y` kills both; marking `"y"` (the alias itself) also
//!   kills `x`, because the lookup checks the alias.
//! * The alias map is a fixed table, not derived from the registry: a provider
//!   renamed in the registry keeps the mark its alias pointed at.

use std::collections::HashSet;

/// `ICON_ALIASES` — provider ids that ride another brand's icon.
pub const ICON_ALIASES: &[(&str, &str)] = &[
    ("perplexity-agent", "perplexity"),
    ("gitlab-duo", "gitlab"),
    ("vercel-ai-gateway", "vercel"),
    ("ollama-search", "ollama"),
    // MiniMax Code rides the existing MiniMax brand mark
    ("minimax-code", "minimax"),
    ("minimax-code-global", "minimax"),
    // Zen is the same opencode.ai brand
    ("opencode-zen", "opencode"),
    // Web-cookie variants ride their brand's existing mark
    ("deepseek-web", "deepseek"),
    ("muse-web", "muse"),
    ("gemini-web", "gemini"),
    ("chatgpt-web", "openai"),
];

fn alias_of(id: &str) -> Option<&'static str> {
    ICON_ALIASES
        .iter()
        .find(|(from, _)| *from == id)
        .map(|(_, to)| *to)
}

/// `normalizeId(providerId)` — `trim().toLowerCase()`, or `""` for a non-string
/// / falsy id. JS returns `""` for anything that is not a non-empty string, and
/// an all-space string trims to `""` too.
pub fn normalize_id(provider_id: Option<&str>) -> String {
    match provider_id {
        Some(s) if !s.trim().is_empty() => s.trim().to_lowercase(),
        _ => String::new(),
    }
}

/// One JS module instance: the alias table plus the session's failed-id set.
#[derive(Default, Debug)]
pub struct IconResolver {
    failed_ids: HashSet<String>,
}

impl IconResolver {
    pub fn new() -> Self {
        Self::default()
    }

    /// `resolveProviderIconId(providerId)` — the icon file id after aliasing, or
    /// `""` when the id is empty or was previously seen to 404.
    pub fn resolve(&self, provider_id: Option<&str>) -> String {
        let id = normalize_id(provider_id);
        if id.is_empty() || self.failed_ids.contains(&id) {
            return String::new();
        }
        let aliased = alias_of(&id).unwrap_or(&id);
        if self.failed_ids.contains(aliased) {
            return String::new();
        }
        aliased.to_string()
    }

    /// `getProviderIconSrc(providerId)` — `/providers/{id}.png`, or `None` when
    /// the resolver has nothing to offer.
    pub fn src(&self, provider_id: Option<&str>) -> Option<String> {
        let id = self.resolve(provider_id);
        (!id.is_empty()).then(|| format!("/providers/{id}.png"))
    }

    /// `markProviderIconMissing(providerId)` — remember the id and its alias, so
    /// later lookups skip the request. A non-string/empty id records nothing.
    pub fn mark_missing(&mut self, provider_id: Option<&str>) {
        let id = normalize_id(provider_id);
        if id.is_empty() {
            return;
        }
        if let Some(aliased) = alias_of(&id) {
            // The source adds the alias only when the id itself aliases to
            // something; `failedIds.add(id)` always runs first.
            self.failed_ids.insert(aliased.to_string());
        }
        self.failed_ids.insert(id);
    }

    /// How many ids this session has marked missing (diagnostics/tests only).
    pub fn missing_count(&self) -> usize {
        self.failed_ids.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_known_and_unknown_ids() {
        let r = IconResolver::new();
        assert_eq!(r.resolve(Some("claude")), "claude");
        assert_eq!(r.src(Some("claude")), Some("/providers/claude.png".into()));
        assert_eq!(r.resolve(Some("not-a-provider")), "not-a-provider");
    }

    #[test]
    fn applies_every_alias() {
        let r = IconResolver::new();
        for (from, to) in ICON_ALIASES {
            assert_eq!(&r.resolve(Some(from)), to, "{from} must ride {to}");
        }
    }

    #[test]
    fn trims_then_lowercases() {
        let r = IconResolver::new();
        assert_eq!(r.resolve(Some("  Claude  ")), "claude");
        assert_eq!(r.resolve(Some("PERPLEXITY-AGENT")), "perplexity");
    }

    #[test]
    fn empty_and_non_string_ids_resolve_to_nothing() {
        let r = IconResolver::new();
        assert_eq!(r.resolve(None), "");
        assert_eq!(r.src(None), None);
        assert_eq!(r.resolve(Some("")), "");
        assert_eq!(r.resolve(Some("   ")), "");
    }

    #[test]
    fn a_marked_id_and_its_alias_stay_missing() {
        let mut r = IconResolver::new();
        r.mark_missing(Some("perplexity-agent"));
        // Both spellings are dead: the id was added and so was the alias.
        assert_eq!(r.resolve(Some("perplexity-agent")), "");
        assert_eq!(r.resolve(Some("perplexity")), "");
        assert_eq!(r.missing_count(), 2);
    }

    #[test]
    fn marking_the_alias_also_kills_the_alias_source() {
        let mut r = IconResolver::new();
        r.mark_missing(Some("openai"));
        // `chatgpt-web` aliases to `openai`, so its lookup sees a failed alias.
        assert_eq!(r.resolve(Some("chatgpt-web")), "");
        assert_eq!(r.resolve(Some("openai")), "");
    }

    #[test]
    fn marking_an_empty_id_records_nothing() {
        let mut r = IconResolver::new();
        r.mark_missing(Some("  "));
        r.mark_missing(None);
        assert_eq!(r.missing_count(), 0);
    }

    #[test]
    fn sessions_are_independent() {
        let mut a = IconResolver::new();
        a.mark_missing(Some("claude"));
        let b = IconResolver::new();
        assert_eq!(a.resolve(Some("claude")), "");
        assert_eq!(b.resolve(Some("claude")), "claude");
    }
}
