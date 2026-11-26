//! Emits model-helpers-core results for `tests/compat/model-helpers-crosscheck.mjs`.
//! Every row carries its input so the crosscheck replays the same call in JS.
//!
//!   cargo run -q -p model-helpers-core --example emit

use model_helpers_core::*;
use serde_json::{json, Map, Value};

fn main() {
    let mut out = Map::new();
    out.insert(
        "CODEX_REVIEW_SUFFIX".into(),
        Value::String(CODEX_REVIEW_SUFFIX.to_string()),
    );

    let ids: Vec<&str> = vec![
        // --- isMuseSparkModel: matches -------------------------------------
        "muse-spark",
        "muse_spark",
        "musespark",
        "muse-spark-1.3",
        "muse-spark_free",
        "muse-spark:beta",
        "muse-spark.1",
        "muse-spark already",
        "x/muse-spark",
        "x/y/muse-spark",
        "/muse-spark",
        "a//muse-spark",
        "MUSE-SPARK",
        "Musespark",
        "musespark-1",
        "muse-spark(xhigh)",
        "x/muse-spark(high)",
        "muse-spark(a)/muse-spark",
        // --- isMuseSparkModel: non-matches ---------------------------------
        "muse-spar",
        "muse--spark",
        "muse__spark",
        "muse-sparks",
        "xmuse-spark",
        "muse-spark/x",
        "MUSE_SPARK1",
        "musespark)",
        "muse-spark)",
        "muse-spark/",
        "muse(a)/x",
        "",
        "a/ ",
        // --- isDeepSeekModel -----------------------------------------------
        "deepseek-r1",
        "DeepSeek-V4",
        "DEEPSEEK-x",
        "x/deepseek-r1",
        "x/y/deepseek-r1",
        "deepseek-pro",
        "deepseek(xhigh)",
        "x/deepseek(high)",
        "deepseek(x)/deepseek-y",
        "deepseek-r1(a)",
        "deepseek-(x)",
        "deepseek",
        "deepseekpro",
        "deepseek.x",
        "deepseek-r1/x",
        "deepseek-r1/",
        // --- isOpencodeFreeTierModel ---------------------------------------
        "mimo-free",
        "x/mimo-free",
        "mimo-free(h)",
        "mimo-FREE",
        "-free",
        "x/-free",
        "free",
        "mimo-free-1",
        "mimo-free/",
        "mimo-free\n",
        "mimo-free\r",
        "mimo-free\r\n",
        "mimo-free\t",
        "mimo-free ",
        "mimo-free\u{a0}",
        "mimo-free\u{2028}",
        "mimo-free\u{2029}",
        "mimo-free\u{3000}",
        "mimo-free\u{feff}",
        "mimo-free\u{85}",
        "mimo-free\u{200b}",
        // --- whitespace inside the muse class ------------------------------
        "muse-spark\u{feff}x",
        "muse-spark\u{85}x",
        "muse-spark\u{3000}x",
        "muse-spark\nx",
        "muse-spark\tx",
        "muse-spark\u{2028}x",
        "muse-spark\u{200b}x",
        // --- trailing paren / trim interplay -------------------------------
        "a(b)",
        "a(b) ",
        "a(b)(c)",
        "a()",
        "a( )",
        "a((b))",
        "a(b) tail",
        "a(b)c",
        "(b)",
        "deepseek-r1(a)\u{85}",
        "deepseek-r1(a)\u{feff}",
        "\u{feff}muse-spark",
        "\u{85}muse-spark",
        "\u{ff4d}muse-spark",
    ];

    let rows: Vec<Value> = ids
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "muse": is_muse_spark_model(&json!(id)),
                "deepseek": is_deepseek_model(&json!(id)),
                "free": is_opencode_free_tier_model(&json!(id)),
            })
        })
        .collect();
    out.insert("predicates".into(), Value::Array(rows));

    let others = [
        ("null", Value::Null),
        ("number", json!(5)),
        ("zero", json!(0)),
        ("bool", json!(true)),
        ("array", json!(["muse-spark"])),
        ("object", json!({"id": "muse-spark"})),
    ];
    let rows: Vec<Value> = others
        .iter()
        .map(|(kind, v)| {
            json!({
                "kind": kind,
                "input": v,
                "muse": is_muse_spark_model(v),
                "deepseek": is_deepseek_model(v),
                "free": is_opencode_free_tier_model(v),
            })
        })
        .collect();
    out.insert("nonString".into(), Value::Array(rows));

    println!("{}", Value::Object(out));
}
