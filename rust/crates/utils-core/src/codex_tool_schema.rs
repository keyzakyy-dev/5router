//! Port of `open-sse/utils/codexToolSchema.js`.
//!
//! Codex's schema validator rejects `\p{...}`/`\P{...}` property escapes, so
//! only those `pattern` strings are removed — every other node passes through
//! unchanged. The JS returns the *same object reference* when nothing changed;
//! Rust has no object identity, so `strip_codex_unsupported_patterns` returns
//! `(Value, removed)` where `removed > 0` is the "changed" signal (ADR-010 D-4).

use serde_json::{Map, Value};

/// `/(^|[^\\])(\\\\)*\\[pP]\{/` — a property escape with an odd number of
/// preceding backslashes (an even count means the backslash itself is escaped,
/// so `\\p{Cc}` is a literal "p").
pub fn has_unicode_property_escape(pattern: &str) -> bool {
    let b = pattern.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            i += 1;
            continue;
        }
        // Count the run of backslashes starting at i.
        let mut run = 0;
        while i + run < b.len() && b[i + run] == b'\\' {
            run += 1;
        }
        let next = i + run;
        // The run is "preceded" by a non-backslash only if at least one
        // backslash here is unescaped. With `run` odd, `[pP]{` after the run is
        // an odd-depth escape.
        if run % 2 == 1
            && next + 1 < b.len()
            && (b[next] == b'p' || b[next] == b'P')
            && b[next + 1] == b'{'
        {
            return true;
        }
        i = next;
    }
    false
}

/// `stripCodexUnsupportedPatterns(schema)` → `(schema, removed)`.
pub fn strip_codex_unsupported_patterns(schema: &Value) -> (Value, usize) {
    let mut removed = 0usize;
    let out = strip_node(schema, &mut removed);
    (out, removed)
}

fn strip_node(node: &Value, removed: &mut usize) -> Value {
    match node {
        Value::Array(items) => {
            let mapped: Vec<Value> = items.iter().map(|i| strip_node(i, removed)).collect();
            Value::Array(mapped)
        }
        Value::Object(map) => strip_object(map, removed),
        _ => node.clone(),
    }
}

fn strip_object(map: &Map<String, Value>, removed: &mut usize) -> Value {
    let mut out = Map::new();
    for (key, value) in map {
        if key == "pattern" {
            if let Value::String(s) = value {
                if has_unicode_property_escape(s) {
                    *removed += 1;
                    continue; // drop the key
                }
            }
        }
        // `properties` maps property *names* (which may be "pattern" or
        // "properties") to schemas, so its keys are never read as keywords.
        if key == "properties" {
            if let Value::Object(props) = value {
                let mut cleaned = Map::new();
                for (name, prop_schema) in props {
                    cleaned.insert(name.clone(), strip_node(prop_schema, removed));
                }
                out.insert(key.clone(), Value::Object(cleaned));
                continue;
            }
        }
        out.insert(key.clone(), strip_node(value, removed));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn property_escape_detection() {
        assert!(has_unicode_property_escape("^\\p{Cc}$"));
        // `\\p{Cc}` is an escaped backslash then a literal "p".
        assert!(!has_unicode_property_escape("^\\\\p{Cc}$"));
        assert!(!has_unicode_property_escape("abc"));
        assert!(has_unicode_property_escape("\\P{L}"));
    }

    #[test]
    fn strips_only_unsupported_patterns() {
        let schema: Value = serde_json::from_str(
            r#"{"type":"object","properties":{"a":{"type":"string","pattern":"^\\p{Cc}$"},"pattern":{"type":"string","pattern":"ok"}},"pattern":"^x$"}"#,
        )
        .unwrap();
        let (out, removed) = strip_codex_unsupported_patterns(&schema);
        assert_eq!(removed, 1);
        let want: Value = serde_json::from_str(
            r#"{"type":"object","properties":{"a":{"type":"string"},"pattern":{"type":"string","pattern":"ok"}},"pattern":"^x$"}"#,
        )
        .unwrap();
        assert_eq!(out, want);
    }

    #[test]
    fn recurses_into_arrays() {
        let schema: Value =
            serde_json::from_str(r#"{"a":[{"pattern":"\\p{L}"},{"pattern":"fine"}]}"#).unwrap();
        let (out, removed) = strip_codex_unsupported_patterns(&schema);
        assert_eq!(removed, 1);
        assert_eq!(out.to_string(), r#"{"a":[{},{"pattern":"fine"}]}"#);
    }

    #[test]
    fn no_change_reports_zero() {
        let schema: Value = serde_json::from_str(r#"{"pattern":"^fine$"}"#).unwrap();
        let (out, removed) = strip_codex_unsupported_patterns(&schema);
        assert_eq!(removed, 0);
        assert_eq!(out, schema);
    }
}
