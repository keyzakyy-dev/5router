//! Port of `src/shared/utils/bulkAdd.js` (ADR-018).
//!
//! The module is pure: one export, `planBulkAdd(lines, existingNames, opts)`,
//! with no imports, no fs/env/network and no module state. Ported in full;
//! `parseLine` stays private, as it is in the source.
//!
//! # Why the planner exists
//!
//! The backend upserts apikey connections **by name**, so a generated name that
//! collides with a saved one replaces that key instead of adding a new one. The
//! planner gap-fills the smallest free `"<base> <n>"` against both existing
//! names and names already assigned in the same batch.
//!
//! # Uppercase "LLM" is deliberate
//!
//! A line matching `^LLM\|/i` is treated as one opaque token whose **name part
//! is the literal `"LLM"`** (not the caller's spelling) and whose apiKey is the
//! whole trimmed line. So `"llm|x"` yields name `"LLM 1"` and apiKey
//! `"llm|x"` — reproduced here exactly.
//!
//! # JS behaviours kept
//!
//! * A line whose apiKey part is empty (`"a|"`) is **dropped**, not an error.
//! * Non-string lines are trimmed to `""` and dropped, but still consume an
//!   iteration: `planBulkAdd("sk", [])` walks `"s"` and `"k"`.
//! * `existingNames` that is not an array becomes `[]`; non-string entries
//!   become `""`. `opts` is destructured with a default, so an explicit `null`
//!   **throws** in JS — [`plan_bulk_add`] takes `Option` and treats `None` as
//!   the default, which is the only shape the caller produces.
//! * Name lookups are case-insensitive via `String.prototype.toLowerCase`
//!   (see `key_access_core::js_to_lower_case` and ADR-017).
//! * Output key order is `name, apiKey, skipped`, with `providerSpecificData`
//!   appended only when present.

use key_access_core::{js_to_lower_case, js_trim};
use serde_json::{Map, Value};

/// Options for [`plan_bulk_add`] — `{ isCloudflareAi }`, default `false`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BulkAddOptions {
    pub is_cloudflare_ai: bool,
}

/// One planned key, in output order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedKey {
    pub name: String,
    pub api_key: String,
    pub skipped: bool,
    /// `{ accountId }` for a 3-part cloudflare line, otherwise absent.
    pub account_id: Option<String>,
}

impl PlannedKey {
    /// The row as the JS function returns it, key order included.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("name".into(), Value::String(self.name.clone()));
        m.insert("apiKey".into(), Value::String(self.api_key.clone()));
        m.insert("skipped".into(), Value::Bool(self.skipped));
        if let Some(account) = &self.account_id {
            let mut psd = Map::new();
            psd.insert("accountId".into(), Value::String(account.clone()));
            m.insert("providerSpecificData".into(), Value::Object(psd));
        }
        Value::Object(m)
    }
}

/// `parseLine(line, { isCloudflareAi })` — private in the source, so private
/// here; its result is only reachable through [`plan_bulk_add`].
fn parse_line(line: &str, opts: BulkAddOptions) -> Option<PlannedKey> {
    if !opts.is_cloudflare_ai && starts_with_llm_ci(line) {
        return Some(PlannedKey {
            name: "LLM".into(),
            api_key: line.to_string(),
            skipped: false,
            account_id: None,
        });
    }

    let parts: Vec<&str> = line.split('|').collect();

    if opts.is_cloudflare_ai && parts.len() >= 3 {
        let base = js_trim(parts[0]);
        // apiKey is everything between the first and last part, rejoined.
        let api_key = js_trim(&parts[1..parts.len() - 1].join("|")).to_string();
        let account = js_trim(parts[parts.len() - 1]);
        return Some(PlannedKey {
            name: if base.is_empty() {
                "Key".into()
            } else {
                base.to_string()
            },
            api_key,
            skipped: false,
            account_id: Some(account.to_string()),
        });
    }

    if parts.len() >= 2 {
        let base = js_trim(parts[0]);
        let api_key = js_trim(&parts[1..].join("|")).to_string();
        return Some(PlannedKey {
            name: if base.is_empty() {
                "Key".into()
            } else {
                base.to_string()
            },
            api_key,
            skipped: false,
            account_id: None,
        });
    }

    Some(PlannedKey {
        name: "Key".into(),
        api_key: js_trim(parts[0]).to_string(),
        skipped: false,
        account_id: None,
    })
}

/// `^LLM\|/i` — ASCII-only case folding by regex semantics.
fn starts_with_llm_ci(line: &str) -> bool {
    let b = line.as_bytes();
    b.len() >= 4
        && b[0].eq_ignore_ascii_case(&b'L')
        && b[1].eq_ignore_ascii_case(&b'L')
        && b[2].eq_ignore_ascii_case(&b'M')
        && b[3] == b'|'
}

/// `planBulkAdd(lines, existingNames, opts)`.
///
/// `lines` are the raw paste lines; non-strings are treated as `""` and
/// dropped, exactly as the source does.
pub fn plan_bulk_add(
    lines: &[Value],
    existing_names: Option<&[Value]>,
    opts: Option<BulkAddOptions>,
) -> Vec<PlannedKey> {
    let opts = opts.unwrap_or_default();
    let existing: Vec<&Value> = existing_names.unwrap_or(&[]).iter().collect();

    let mut used: Vec<String> = existing
        .iter()
        .map(|n| match n {
            Value::String(s) => js_to_lower_case(s),
            _ => String::new(),
        })
        .collect();

    let mut out = Vec::new();
    for raw in lines {
        let line = match raw {
            Value::String(s) => js_trim(s),
            _ => "",
        };
        if line.is_empty() {
            continue;
        }
        let Some(parsed) = parse_line(line, opts) else {
            continue;
        };
        if parsed.api_key.is_empty() {
            continue;
        }

        // Gap-fill from 1: the smallest free "<base> <n>".
        let mut idx = 1u64;
        let name = loop {
            let candidate = format!("{} {}", parsed.name, idx);
            if !used.contains(&js_to_lower_case(&candidate)) {
                break candidate;
            }
            idx += 1;
        };
        used.push(js_to_lower_case(&name));

        out.push(PlannedKey { name, ..parsed });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plan(lines: &[&str], existing: &[&str]) -> Vec<String> {
        let l: Vec<Value> = lines.iter().map(|s| json!(s)).collect();
        let e: Vec<Value> = existing.iter().map(|s| json!(s)).collect();
        plan_bulk_add(&l, Some(&e), None)
            .into_iter()
            .map(|p| p.name)
            .collect()
    }

    #[test]
    fn gap_fills_smallest_free_index() {
        assert_eq!(
            plan(&["sk-a", "sk-b", "sk-c", "sk-d"], &["Key 3", "Key 5"]),
            vec!["Key 1", "Key 2", "Key 4", "Key 6"]
        );
        assert_eq!(
            plan(&["sk-a", "sk-b"], &["Key 1", "Key 2"]),
            vec!["Key 3", "Key 4"]
        );
        assert_eq!(
            plan(&["sk-a", "sk-b", "sk-c"], &["Key 1"]),
            vec!["Key 2", "Key 3", "Key 4"]
        );
    }

    #[test]
    fn llm_lines_use_the_literal_uppercase_name() {
        let l = vec![json!("llm|1412752987604207|secret")];
        let out = plan_bulk_add(&l, None, None);
        assert_eq!(out[0].name, "LLM 1");
        assert_eq!(out[0].api_key, "llm|1412752987604207|secret");
    }

    #[test]
    fn empty_apikey_lines_are_dropped() {
        let l = vec![json!("a|"), json!("a||c")];
        let out = plan_bulk_add(
            &l,
            None,
            Some(BulkAddOptions {
                is_cloudflare_ai: true,
            }),
        );
        assert!(out.is_empty());
    }

    #[test]
    fn cloudflare_three_part_lines_carry_account_id() {
        let l = vec![json!("main|sk-key1|acc123")];
        let out = plan_bulk_add(
            &l,
            None,
            Some(BulkAddOptions {
                is_cloudflare_ai: true,
            }),
        );
        assert_eq!(out[0].name, "main 1");
        assert_eq!(out[0].api_key, "sk-key1");
        assert_eq!(out[0].account_id.as_deref(), Some("acc123"));
    }

    #[test]
    fn non_string_lines_are_dropped() {
        // A JS string argument is iterated character by character.
        let l = vec![json!("s"), json!("k")];
        let out = plan_bulk_add(&l, None, None);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].api_key, "s");
        // A number coercion is impossible through the typed API; the JS result
        // there is `""` and dropped.
    }

    #[test]
    fn existing_names_are_case_insensitive() {
        assert_eq!(plan(&["a|b"], &["a 1 ", "A 2"]), vec!["a 1"]);
        assert_eq!(plan(&["sk"], &["key 1"]), vec!["Key 2"]);
    }

    #[test]
    fn json_shape_matches_js_key_order() {
        let l = vec![json!("main|sk|acc")];
        let out = plan_bulk_add(
            &l,
            None,
            Some(BulkAddOptions {
                is_cloudflare_ai: true,
            }),
        );
        assert_eq!(
            serde_json::to_string(&out[0].to_json()).unwrap(),
            r#"{"name":"main 1","apiKey":"sk","skipped":false,"providerSpecificData":{"accountId":"acc"}}"#
        );
    }
}
