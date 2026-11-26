//! Pure parts of `open-sse/utils/claudeCliVersion.js` (ADR-010 D-7).
//!
//! Ported: `cmp`, `VERSION_RE`, `setClaudeCliFallback`, `getClaudeCliVersion`,
//! `applyClaudeCliVersion`.
//!
//! **Deferred (Fase 5):** `lookup`, `ensureClaudeCliVersion`, the npm `fetch`,
//! the `AbortController` timeout, and the TTL timer. Those need an HTTP client,
//! and none of them are pure. They are not represented here at all, so nothing
//! can mistake this module for a complete port.

use std::collections::BTreeMap;

/// Sanity floor; a module that loads before shared.js must still send a real
/// version Anthropic would accept.
pub const DEFAULT_FALLBACK: &str = "2.1.322";

/// `VERSION_RE = /^\d+\.\d+\.\d+$/`.
pub fn is_version(s: &str) -> bool {
    let mut parts = 0;
    let mut digits_in_part = 0;
    for ch in s.chars() {
        if ch == '.' {
            if digits_in_part == 0 {
                return false;
            }
            parts += 1;
            digits_in_part = 0;
        } else if ch.is_ascii_digit() {
            digits_in_part += 1;
        } else {
            return false;
        }
    }
    parts == 2 && digits_in_part > 0
}

/// `cmp(a, b)` over the first three numeric components.
fn cmp(a: &str, b: &str) -> i32 {
    let pa: Vec<u64> = a.split('.').map(|x| x.parse().unwrap_or(0)).collect();
    let pb: Vec<u64> = b.split('.').map(|x| x.parse().unwrap_or(0)).collect();
    for i in 0..3 {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        if x != y {
            return if x < y { -1 } else { 1 };
        }
    }
    0
}

pub struct ClaudeCliVersion {
    fallback: String,
    current: Option<String>,
    /// `process.env.CLAUDE_CLI_VERSION` when it validates; pins the version.
    pinned: Option<String>,
}

impl ClaudeCliVersion {
    /// `pinned` mirrors the env read; the caller supplies it (env is read at boot).
    pub fn new(pinned: Option<String>) -> Self {
        let pinned = pinned.filter(|v| is_version(v));
        Self {
            fallback: DEFAULT_FALLBACK.to_string(),
            current: None,
            pinned,
        }
    }

    /// `setClaudeCliFallback` — only a higher valid version raises the floor.
    pub fn set_fallback(&mut self, version: &str) {
        if is_version(version) && cmp(version, &self.fallback) > 0 {
            self.fallback = version.to_string();
        }
    }

    /// `getClaudeCliVersion`.
    pub fn get(&self) -> String {
        if let Some(p) = &self.pinned {
            return p.clone();
        }
        match &self.current {
            Some(c) if cmp(c, &self.fallback) > 0 => c.clone(),
            _ => self.fallback.clone(),
        }
    }

    /// The deferred `lookup` writes here; kept on the type so Fase 5 can wire it
    /// without changing call sites.
    #[allow(dead_code)]
    pub fn set_current(&mut self, version: Option<String>) {
        self.current = version.filter(|v| is_version(v));
    }

    /// `applyClaudeCliVersion` over an ordered header map. Returns `None` when the
    /// input was null and no rewrite happened.
    pub fn apply_headers(
        &self,
        headers: Option<BTreeMap<String, String>>,
    ) -> Option<BTreeMap<String, String>> {
        let headers = headers?;
        let v = self.get();
        if !is_version(&v) || cmp(&v, "1.0.0") < 0 {
            return Some(headers);
        }
        Some(
            headers
                .into_iter()
                .map(|(k, val)| (k, rewrite(&val, &v)))
                .collect(),
        )
    }
}

/// Replace every `claude-cli/x.y.z` with `claude-cli/<v>`.
///
/// The JS pattern is `/claude-cli\/\d+\.\d+\.\d+/g` — **not** anchored to a word
/// boundary, so `notclaude-cli/1.1.1` becomes `notclaude-cli/2.1.322`. A scan at
/// character starts reproduces that; requiring a leading boundary would not.
fn rewrite(value: &str, version: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let bytes = value.as_bytes();
    const PREFIX: &[u8] = b"claude-cli/";
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(PREFIX) {
            let mut j = i + PREFIX.len();
            // \d+\.\d+\.\d+
            let mut groups = 0;
            let mut last_was_digit = false;
            while j < bytes.len() {
                let b = bytes[j];
                if b.is_ascii_digit() {
                    last_was_digit = true;
                    j += 1;
                } else if b == b'.' && last_was_digit && groups < 2 {
                    groups += 1;
                    last_was_digit = false;
                    j += 1;
                } else {
                    break;
                }
            }
            if groups == 2 && last_was_digit {
                out.push_str("claude-cli/");
                out.push_str(version);
                i = j;
                continue;
            }
        }
        let ch = value[i..].chars().next().expect("valid utf-8");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_shape() {
        assert!(is_version("2.1.322"));
        assert!(!is_version("2.1"));
        assert!(!is_version("2.1.322.1"));
        assert!(!is_version("x.y.z"));
        assert!(!is_version(""));
    }

    #[test]
    fn ordering() {
        assert_eq!(cmp("2.1.322", "2.1.322"), 0);
        assert_eq!(cmp("9.9.9", "2.1.322"), 1);
        assert_eq!(cmp("1.0.0", "2.1.322"), -1);
    }

    #[test]
    fn fallback_only_rises() {
        let mut c = ClaudeCliVersion::new(None);
        assert_eq!(c.get(), "2.1.322");
        c.set_fallback("9.9.9");
        assert_eq!(c.get(), "9.9.9");
        c.set_fallback("1.0.0"); // lower: ignored
        assert_eq!(c.get(), "9.9.9");
        c.set_fallback("garbage"); // invalid: ignored
        assert_eq!(c.get(), "9.9.9");
    }

    #[test]
    fn pinned_wins() {
        let c = ClaudeCliVersion::new(Some("3.4.5".into()));
        assert_eq!(c.get(), "3.4.5");
        let bad = ClaudeCliVersion::new(Some("nope".into()));
        assert_eq!(bad.get(), "2.1.322");
    }

    #[test]
    fn header_rewrite() {
        let c = ClaudeCliVersion::new(None);
        let mut h = BTreeMap::new();
        h.insert(
            "user-agent".to_string(),
            "x claude-cli/0.1.0 y claude-cli/2.0.0".to_string(),
        );
        h.insert("other".to_string(), "n".to_string());
        let out = c.apply_headers(Some(h)).unwrap();
        assert_eq!(
            out["user-agent"],
            "x claude-cli/2.1.322 y claude-cli/2.1.322"
        );
        assert_eq!(out["other"], "n");
        assert_eq!(c.apply_headers(None), None);
    }

    #[test]
    fn rewrite_leaves_other_shapes_alone() {
        let c = ClaudeCliVersion::new(None);
        let mut h = BTreeMap::new();
        h.insert("a".into(), "claude-cli/1.1".into()); // only two components
        h.insert("b".into(), "notclaude-cli/1.1.1".into());
        let out = c.apply_headers(Some(h)).unwrap();
        assert_eq!(out["a"], "claude-cli/1.1");
        // The JS pattern is unanchored, so it matches inside "notclaude-cli/…".
        assert_eq!(out["b"], "notclaude-cli/2.1.322");
    }
}
