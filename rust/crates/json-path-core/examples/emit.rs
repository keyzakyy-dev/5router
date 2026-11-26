//! JSON harness for `tests/compat/json-path-crosscheck.mjs`.
//!
//!   cargo run -q -p json-path-core --example emit
//!   cargo run -q -p json-path-core --example emit -- <subcommand> <args...>
//!
//! Subcommands:
//!
//!   extract <root_json> <paths_json>   one `extractJsonPath` case
//!   num <literal>                      `js_number_to_string` for a float literal
//!
//! `num` exists because `NaN` and `Infinity` cannot be held by a
//! `serde_json::Number`; the crosscheck feeds them here to prove the formatting
//! parity that the JSON path can only imply.

use json_path_core::{extract_json_path, js_number_to_string};
use serde_json::{json, Value};

fn parse(raw: &str) -> Value {
    serde_json::from_str(raw).expect("argument must be JSON")
}

/// Parse `[["a"],["b","c"]]` into the borrowed slice shape the API takes.
fn paths_from(value: &Value) -> Vec<Vec<String>> {
    value
        .as_array()
        .expect("paths must be a JSON array")
        .iter()
        .map(|path| {
            path.as_array()
                .expect("each path must be an array")
                .iter()
                .map(|k| k.as_str().expect("keys must be strings").to_string())
                .collect()
        })
        .collect()
}

fn extract(root: &Value, paths: &Value) -> Value {
    let owned = paths_from(paths);
    let borrowed: Vec<Vec<&str>> = owned
        .iter()
        .map(|p| p.iter().map(String::as_str).collect())
        .collect();
    let slices: Vec<&[&str]> = borrowed.iter().map(Vec::as_slice).collect();
    json!(extract_json_path(root, &slices))
}

fn one(args: &[String]) -> Value {
    match args.first().map(String::as_str) {
        Some("extract") if args.len() == 3 => extract(&parse(&args[1]), &parse(&args[2])),
        Some("num") if args.len() == 2 => {
            let n: f64 = args[1].parse().expect("literal must be a float");
            json!(js_number_to_string(n))
        }
        // `bits` takes the f64's bit pattern, so a decimal literal cannot round
        // to a different value between the two sides.
        Some("bits") if args.len() == 2 => {
            let bits = u64::from_str_radix(&args[1], 16).expect("bits must be hex");
            json!(js_number_to_string(f64::from_bits(bits)))
        }
        _ => {
            eprintln!("usage: emit [extract <root> <paths> | num <literal>]");
            std::process::exit(64)
        }
    }
}

fn all() -> Value {
    // (name, root, paths)
    let cases: Vec<(&str, Value, Value)> = vec![
        ("simple", json!({"a": "x"}), json!([["a"]])),
        (
            "nested",
            json!({"a": {"b": {"c": "x"}}}),
            json!([["a", "b", "c"]]),
        ),
        ("missing-key", json!({"a": {}}), json!([["a", "b"]])),
        (
            "null-mid-then-next",
            json!({"a": null, "b": "y"}),
            json!([["a", "x"], ["b"]]),
        ),
        ("trim", json!({"a": "  x  "}), json!([["a"]])),
        (
            "blank-skipped",
            json!({"a": "   ", "b": "y"}),
            json!([["a"], ["b"]]),
        ),
        (
            "empty-string-skipped",
            json!({"a": "", "b": "y"}),
            json!([["a"], ["b"]]),
        ),
        (
            "first-wins",
            json!({"a": "1", "b": "2"}),
            json!([["a"], ["b"]]),
        ),
        ("number", json!({"a": 5}), json!([["a"]])),
        ("number-zero", json!({"a": 0}), json!([["a"]])),
        ("number-float", json!({"a": 1.5}), json!([["a"]])),
        ("number-neg", json!({"a": -1.5}), json!([["a"]])),
        // Exact-tie values reached through `serde_json::Number`. Each literal is
        // the JS rendering of the f64, so `serde_json` parses it back to the same
        // bits (except where noted in the crosscheck's limits section).
        (
            "tie-positive",
            json!({"a": 1912743926583305.2}),
            json!([["a"]]),
        ),
        (
            "tie-decimal",
            json!({"a": 31442975297735.812}),
            json!([["a"]]),
        ),
        (
            "tie-negative",
            json!({"a": -1983158328230103.2}),
            json!([["a"]]),
        ),
        (
            "bool-skipped",
            json!({"a": true, "b": "y"}),
            json!([["a"], ["b"]]),
        ),
        (
            "array-skipped",
            json!({"a": [1], "b": "y"}),
            json!([["a"], ["b"]]),
        ),
        (
            "object-skipped",
            json!({"a": {"x": 1}, "b": "y"}),
            json!([["a"], ["b"]]),
        ),
        ("null-root", Value::Null, json!([["a"]])),
        ("primitive-root", json!(5), json!([["a"]])),
        ("string-root", json!("s"), json!([["a"]])),
        ("array-root", json!([]), json!([["a"]])),
        ("empty-paths", json!({"a": "x"}), json!([])),
        ("empty-path", json!({"a": "x"}), json!([[]])),
        (
            "deep-then-fallback",
            json!({"a": {"b": null}, "c": "z"}),
            json!([["a", "b", "d"], ["c"]]),
        ),
        (
            "number-under-path",
            json!({"a": {"n": 42}}),
            json!([["a", "n"]]),
        ),
        (
            "unicode-trim",
            json!({"a": "\u{a0}x\u{a0}"}),
            json!([["a"]]),
        ),
    ];

    let rows: Vec<Value> = cases
        .iter()
        .map(|(name, root, paths)| {
            json!({
                "name": name,
                "root": root,
                "paths": paths,
                "result": extract(root, paths),
            })
        })
        .collect();

    // `String(n)` cases. The input is carried as a **literal string**, not a
    // JSON number: `serde_json` serialises `NaN`/`Infinity` as `null`, which
    // would silently erase the very cases the harness exists to prove.
    let numbers: Vec<(f64, &str, &str)> = vec![
        (0.0, "0", "0"),
        (1.0, "1", "1"),
        (-1.0, "-1", "-1"),
        (1.5, "1.5", "1.5"),
        (0.1, "0.1", "0.1"),
        (1.0 / 3.0, "0.3333333333333333", "0.3333333333333333"),
        (1e20, "100000000000000000000", "100000000000000000000"),
        (1e21, "1e+21", "1e+21"),
        (1e-6, "0.000001", "0.000001"),
        (1e-7, "1e-7", "1e-7"),
        (1e300, "1e+300", "1e+300"),
        (5e-324, "5e-324", "5e-324"),
        (9007199254740992.0, "9007199254740992", "9007199254740992"),
        // Exact ties: `{:e}` would print an odd last digit here.
        (
            1912743926583305.2,
            "1912743926583305.2",
            "1912743926583305.2",
        ),
        (
            31442975297735.812,
            "31442975297735.812",
            "31442975297735.812",
        ),
        (
            -1983158328230103.2,
            "-1983158328230103.2",
            "-1983158328230103.2",
        ),
        (
            1692423192126026.2,
            "1692423192126026.2",
            "1692423192126026.2",
        ),
        (
            -90581637929303.62,
            "-90581637929303.62",
            "-90581637929303.62",
        ),
        (f64::NAN, "NaN", "NaN"),
        (f64::INFINITY, "Infinity", "Infinity"),
        (f64::NEG_INFINITY, "-Infinity", "-Infinity"),
    ];
    let number_rows: Vec<Value> = numbers
        .iter()
        .map(|(n, literal, want)| {
            json!({
                "inputLiteral": literal,
                "result": js_number_to_string(*n),
                "expectedFromSource": want,
            })
        })
        .collect();

    json!({ "cases": rows, "numbers": number_rows })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = if args.is_empty() { all() } else { one(&args) };
    println!("{}", serde_json::to_string(&out).expect("serialise"));
}
