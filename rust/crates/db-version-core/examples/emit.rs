//! Emits db-version-core results as JSON for `tests/compat/db-version-crosscheck.mjs`.
//!
//! Timezone cases: the caller passes local components computed from an instant,
//! so the same instant in three zones produces three different slugs. The
//! crosscheck computes the JS side from the same instant under `TZ=` and
//! compares both the components and the slug.

use db_version_core::{parse_package_version, timestamp_slug};
use serde_json::{json, Value};

struct Instant {
    name: &'static str,
    /// The instant, as `YYYY-MM-DDTHH:MM:SSZ`. The caller derives local fields.
    utc: &'static str,
}

fn main() {
    let mut out = serde_json::Map::new();

    // --- slug from explicit local components --------------------------------
    let components: Vec<(&str, i64, u32, u32, u32, u32, u32)> = vec![
        ("plain", 2026, 1, 2, 3, 4, 5),
        ("singleDigits", 2026, 1, 2, 3, 4, 5),
        ("midnight", 2026, 1, 1, 0, 0, 0),
        ("yearRollover", 2025, 12, 31, 23, 59, 59),
        ("monthRollover", 2026, 2, 1, 0, 0, 0),
        ("dstEve", 2026, 3, 29, 1, 30, 0),
        ("twoDigit", 2025, 12, 28, 14, 30, 45),
    ];
    let slugs: Vec<Value> = components
        .iter()
        .map(|(name, y, mo, d, h, mi, s)| {
            json!({
                "name": name,
                "components": [y, mo, d, h, mi, s],
                "slug": timestamp_slug(*y, *mo, *d, *h, *mi, *s),
            })
        })
        .collect();
    out.insert("timestampSlug".into(), Value::Array(slugs));

    // --- instant -> slug, where the crosscheck supplies the local fields -----
    // `localComponents` is filled by the crosscheck itself: it sends the fields
    // for each (instant, timezone) pair so Rust formats exactly what JS saw.
    let instants: Vec<Instant> = vec![
        Instant {
            name: "utcNoon",
            utc: "2026-01-02T03:04:05Z",
        },
        Instant {
            name: "yearEnd",
            utc: "2025-12-31T23:59:59Z",
        },
        Instant {
            name: "dstEdge",
            utc: "2026-03-29T01:30:00Z",
        },
        Instant {
            name: "monthStart",
            utc: "2026-02-01T00:00:00Z",
        },
    ];
    out.insert(
        "instants".into(),
        json!(instants
            .iter()
            .map(|i| json!({"name": i.name, "utc": i.utc}))
            .collect::<Vec<_>>()),
    );

    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(local_arg) = args.first() {
        let pairs: Value = serde_json::from_str(local_arg).expect("json arg");
        let rendered: Vec<Value> = pairs
            .as_array()
            .expect("array")
            .iter()
            .map(|p| {
                let name = p.get("name").and_then(Value::as_str).unwrap_or("?");
                let tz = p.get("tz").and_then(Value::as_str).unwrap_or("?");
                let c = p.get("components").and_then(Value::as_array).expect("components");
                let n = |i: usize| c[i].as_i64().expect("number");
                json!({
                    "name": name, "tz": tz,
                    "slug": timestamp_slug(n(0), n(1) as u32, n(2) as u32, n(3) as u32, n(4) as u32, n(5) as u32),
                })
            })
            .collect();
        out.insert("instantSlugs".into(), Value::Array(rendered));
    }

    // --- version parsing ----------------------------------------------------
    let cases: Vec<(&str, &str)> = vec![
        // The actual file, so the case cannot rot independently of it.
        ("realFile", include_str!("../../../../package.json")),
        ("string", r#"{"version":"0.5.123"}"#),
        ("nonSemverString", r#"{"version":"abc"}"#),
        ("vPrefixed", r#"{"version":"v1"}"#),
        ("emptyString", r#"{"version":""}"#),
        ("nullVersion", r#"{"version":null}"#),
        ("missingVersion", "{}"),
        ("zero", r#"{"version":0}"#),
        ("false", r#"{"version":false}"#),
        ("true", r#"{"version":true}"#),
        ("number", r#"{"version":123}"#),
        ("float", r#"{"version":1.5}"#),
        ("arrayOne", r#"{"version":["1"]}"#),
        ("arrayTwo", r#"{"version":["a","b"]}"#),
        ("arrayWithNull", r#"{"version":["a",null]}"#),
        ("arrayEmpty", r#"{"version":[]}"#),
        ("object", r#"{"version":{"a":1}}"#),
        ("invalidJson", "not json"),
        ("emptyFile", ""),
        ("jsonNull", "null"),
        ("jsonString", "\"hello\""),
        ("jsonArray", "[]"),
        ("jsonNumber", "123"),
    ];
    let parsed: Vec<Value> = cases
        .iter()
        .map(|(name, text)| {
            let v = parse_package_version(text);
            json!({
                "name": name,
                "input": text,
                "display": v.display,
                // The raw value keeps its JSON type; the crosscheck compares it
                // against `pkg.version || "0.0.0"` without stringification.
                "raw": v.raw,
            })
        })
        .collect();
    out.insert("parseVersion".into(), Value::Array(parsed));

    // Numeric formatting vectors, so a JS-non-identical rendering shows up as a
    // diff rather than hiding behind a string comparison of the same value.
    let number_cases: Vec<(&str, &str)> = vec![
        ("int", r#"{"version":123}"#),
        ("float", r#"{"version":1.5}"#),
        ("floatOne", r#"{"version":1.0}"#),
        ("tenth", r#"{"version":0.1}"#),
        ("expPos", r#"{"version":1e21}"#),
        ("expNeg", r#"{"version":1e-7}"#),
        ("expLowerBound", r#"{"version":1e-6}"#),
        ("bigInt", r#"{"version":123456789012345678901}"#),
        ("neg", r#"{"version":-5}"#),
        ("negZero", r#"{"version":-0.0}"#),
    ];
    let numbers: Vec<Value> = number_cases
        .iter()
        .map(|(name, text)| {
            let v = parse_package_version(text);
            json!({"name": name, "display": v.display})
        })
        .collect();
    out.insert("numberFormatting".into(), Value::Array(numbers));

    println!(
        "{}",
        serde_json::to_string(&Value::Object(out)).expect("serialise")
    );
}
