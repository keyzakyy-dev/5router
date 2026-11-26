//! Emits bulk-add-core results for `tests/compat/bulk-add-crosscheck.mjs`.
//! Each row carries its input, so the crosscheck replays the same call in JS.
//!
//!   cargo run -q -p bulk-add-core --example emit

use bulk_add_core::*;
use serde_json::{json, Map, Value};

fn main() {
    let mut out = Map::new();

    struct Case {
        lines: Value,
        existing: Option<Value>,
        cloudflare: Option<bool>,
    }

    let cases: Vec<(&str, Case)> = vec![
        (
            "indexOnly",
            Case {
                lines: json!(["sk-a", "sk-b", "sk-c"]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "gapFill",
            Case {
                lines: json!(["sk-a", "sk-b", "sk-c", "sk-d"]),
                existing: Some(json!(["Key 3", "Key 5"])),
                cloudflare: None,
            },
        ),
        (
            "continuesPastHighest",
            Case {
                lines: json!(["sk-a", "sk-b"]),
                existing: Some(json!(["Key 1", "Key 2"])),
                cloudflare: None,
            },
        ),
        (
            "blankLines",
            Case {
                lines: json!(["sk-a", "   ", "", "sk-b"]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "withinBatchUnique",
            Case {
                lines: json!(["sk-a", "sk-b", "sk-c"]),
                existing: Some(json!(["Key 1"])),
                cloudflare: None,
            },
        ),
        (
            "customName",
            Case {
                lines: json!(["Prod|sk-1", "Prod|sk-2"]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "customNameAvoidsExisting",
            Case {
                lines: json!(["Prod|sk-new"]),
                existing: Some(json!(["Prod 1"])),
                cloudflare: None,
            },
        ),
        (
            "pipesInApiKey",
            Case {
                lines: json!(["Prod|sk|with|pipes"]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "cloudflareThree",
            Case {
                lines: json!(["main|sk-key1|acc123", "main|sk-key2|def789"]),
                existing: Some(json!([])),
                cloudflare: Some(true),
            },
        ),
        (
            "cloudflareTwo",
            Case {
                lines: json!(["main|sk-key1"]),
                existing: Some(json!([])),
                cloudflare: Some(true),
            },
        ),
        (
            "cloudflareOne",
            Case {
                lines: json!(["sk-key1"]),
                existing: Some(json!([])),
                cloudflare: Some(true),
            },
        ),
        (
            "noInput",
            Case {
                lines: json!([]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "blankOnly",
            Case {
                lines: json!(["", "  "]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "trims",
            Case {
                lines: json!(["  Prod  |  sk-1  "]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "emptyNamePart",
            Case {
                lines: json!(["|sk-1"]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "nonArrayExisting",
            Case {
                lines: json!(["sk-a"]),
                existing: None,
                cloudflare: None,
            },
        ),
        (
            "llmOpaque",
            Case {
                lines: json!(["LLM|1412752987604207|PYVRCdb9ZAnsZZk63RBlNQzApKk"]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "llmLowercase",
            Case {
                lines: json!(["llm|1412752987604207|PYVRCdb9ZAnsZZk63RBlNQzApKk"]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "cloudflareStillParses",
            Case {
                lines: json!(["main|sk-key1|acc123"]),
                existing: Some(json!([])),
                cloudflare: Some(true),
            },
        ),
        // --- edges beyond the suite -------------------------------------
        (
            "llmPrefixNotOpaqueWhenLonger",
            Case {
                lines: json!(["LLMX|a"]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "emptyApiKeyDropped",
            Case {
                lines: json!(["a|"]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "emptyApiKeyDroppedCf",
            Case {
                lines: json!(["a||c"]),
                existing: Some(json!([])),
                cloudflare: Some(true),
            },
        ),
        (
            "trailingPipeCf",
            Case {
                lines: json!(["a|b|"]),
                existing: Some(json!([])),
                cloudflare: Some(true),
            },
        ),
        (
            "firstPipeCf",
            Case {
                lines: json!(["|b|c"]),
                existing: Some(json!([])),
                cloudflare: Some(true),
            },
        ),
        (
            "llmInCloudflareModeIsNotOpaque",
            Case {
                lines: json!(["LLM|x|y"]),
                existing: Some(json!([])),
                cloudflare: Some(true),
            },
        ),
        (
            "existingNonStrings",
            Case {
                lines: json!(["sk"]),
                existing: Some(json!([null, 5, "key 1"])),
                cloudflare: None,
            },
        ),
        (
            "existingCaseInsensitive",
            Case {
                lines: json!(["a|b"]),
                existing: Some(json!(["a 1 ", "A 2"])),
                cloudflare: None,
            },
        ),
        (
            "nonStringLinesDropped",
            Case {
                lines: json!([1, null, true]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "extraPipesWithoutCf",
            Case {
                lines: json!(["a|b|c"]),
                existing: Some(json!([])),
                cloudflare: None,
            },
        ),
        (
            "cfNotEnoughParts",
            Case {
                lines: json!(["a"]),
                existing: Some(json!([])),
                cloudflare: Some(true),
            },
        ),
        (
            "cfEmptyLine",
            Case {
                lines: json!([""]),
                existing: Some(json!([])),
                cloudflare: Some(true),
            },
        ),
        (
            "mixedBases",
            Case {
                lines: json!(["a|1", "b|2", "a|3", "Key|4"]),
                existing: Some(json!(["a 1", "Key 2"])),
                cloudflare: None,
            },
        ),
    ];

    let rows: Vec<Value> = cases
        .iter()
        .map(|(name, c)| {
            let lines = c.lines.as_array().cloned().unwrap_or_default();
            let existing = c.existing.as_ref().and_then(|e| e.as_array().cloned());
            let opts = c.cloudflare.map(|cf| BulkAddOptions {
                is_cloudflare_ai: cf,
            });
            let result: Vec<Value> = plan_bulk_add(&lines, existing.as_deref(), opts)
                .iter()
                .map(PlannedKey::to_json)
                .collect();
            json!({
                "name": name,
                "lines": c.lines,
                "existing": c.existing,
                "cloudflare": c.cloudflare,
                "out": result,
            })
        })
        .collect();
    out.insert("planBulkAdd".into(), Value::Array(rows));

    println!("{}", Value::Object(out));
}
