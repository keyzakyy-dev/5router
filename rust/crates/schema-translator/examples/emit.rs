//! Emits `concerns/reasoning` results as JSON for
//! `tests/compat/reasoning-crosscheck.mjs`.
//!
//! Each row carries its own input so the JS side runs the same values through
//! the live module. `liftReasoningAliases` is emitted as `{changed, value}`:
//! `changed: false` is JS returning its own argument, `true` is a new object.
//! Comparing JSON alone would hide that difference — `stream.js:236` keys off
//! reference identity.

use schema_translator::concerns::message::{
    collapse_text_parts, strip_anthropic_billing_header, strip_anthropic_billing_header_value,
    CollapsedParts,
};
use schema_translator::concerns::param_support::strip_unsupported_params;
use schema_translator::concerns::reasoning::{
    extract_reasoning_text, extract_text_content, lift_reasoning_aliases, reasoning_delta,
};
use schema_translator::concerns::thinking::{
    budget_to_effort, budget_to_level, effort_to_budget, effort_to_thinking_level, EFFORT_LEVELS,
    LEVEL_TO_BUDGET,
};
use schema_translator::concerns::thinking_unified::{
    capture_thinking, extract_thinking, parse_suffix, strip_thinking_suffix, ThinkingOverride,
};
use serde_json::{json, Value};

fn delta_row(name: &str, text: &str, with_role: Option<bool>) -> Value {
    // `withRole` absent and `withRole: undefined` are the same JS call; both are
    // `None` here, and the crosscheck proves they agree.
    let serialised = serde_json::to_string(&reasoning_delta(text, with_role))
        .expect("a Value always serialises");
    json!({
        "name": name,
        "text": text,
        "withRole": with_role,
        "json": serialised,
    })
}

fn extract_row(name: &str, delta: Value) -> Value {
    json!({
        "name": name,
        "delta": delta,
        "text": extract_reasoning_text(&delta),
    })
}

fn lift_row(name: &str, delta: Value) -> Value {
    let lifted = lift_reasoning_aliases(&delta);
    json!({
        "name": name,
        "delta": delta,
        "changed": lifted.is_some(),
        "json": lifted.map(|v| serde_json::to_string(&v).expect("serialise")),
    })
}

fn main() {
    let mut out = serde_json::Map::new();

    // --- reasoningDelta -----------------------------------------------------
    out.insert(
        "reasoningDelta".into(),
        Value::Array(vec![
            delta_row("noArg", "x", None),
            delta_row("explicitFalse", "x", Some(false)),
            delta_row("explicitTrue", "x", Some(true)),
            delta_row("emptyText", "", None),
            delta_row("emptyTextWithRole", "", Some(true)),
            delta_row("unicode", "héllo 😀", None),
            delta_row("unicodeWithRole", "héllo 😀", Some(true)),
        ]),
    );

    // --- extractReasoningText ----------------------------------------------
    out.insert(
        "extractReasoningText".into(),
        Value::Array(vec![
            extract_row("reasoningContent", json!({"reasoning_content": "abc"})),
            extract_row("reasoningFallback", json!({"reasoning": "xyz"})),
            extract_row(
                "emptyReasoningContentFallsThrough",
                json!({"reasoning_content": "", "reasoning": "y"}),
            ),
            extract_row(
                "detailsHeterogeneous",
                json!({"reasoning_details": [{"text": "a"}, {"content": "b"}, "c"]}),
            ),
            extract_row(
                "detailsFalsyTextUsesContent",
                json!({"reasoning_details": [{"text": false, "content": "c"}]}),
            ),
            extract_row(
                "detailsEmptyTextUsesContent",
                json!({"reasoning_details": [{"text": "", "content": "c"}]}),
            ),
            extract_row(
                "detailsNumberText",
                json!({"reasoning_details": [{"text": 5}]}),
            ),
            extract_row(
                "detailsFloatText",
                json!({"reasoning_details": [{"text": 5.5}]}),
            ),
            extract_row(
                "detailsBigText",
                json!({"reasoning_details": [{"text": 1e21}]}),
            ),
            extract_row(
                "detailsTinyText",
                json!({"reasoning_details": [{"text": 1e-7}]}),
            ),
            extract_row(
                "detailsBoolText",
                json!({"reasoning_details": [{"text": true}]}),
            ),
            extract_row(
                "detailsObjectText",
                json!({"reasoning_details": [{"text": {"a": 1}}]}),
            ),
            extract_row(
                "detailsArrayText",
                json!({"reasoning_details": [{"text": [1, [2, 3]]}]}),
            ),
            extract_row(
                "detailsNullAndNumber",
                json!({"reasoning_details": [null, 7]}),
            ),
            extract_row("detailsEmptyArray", json!({"reasoning_details": []})),
            extract_row(
                "detailsNoSeparator",
                json!({"reasoning_details": [{"text": null, "content": "a"}, {"text": "b"}]}),
            ),
            extract_row(
                "mistralThinking",
                json!({"content": [
                    {"type": "thinking", "thinking": "a"},
                    {"type": "text", "text": "b"},
                    {"type": "thinking", "thinking": [
                        {"type": "text", "text": "c"}, {"type": "x", "text": "z"}
                    ]}
                ]}),
            ),
            extract_row(
                "mistralNullPart",
                json!({"content": [null, {"type": "thinking", "thinking": "x"}]}),
            ),
            extract_row(
                "mistralThinkingNonString",
                json!({"content": [{"type": "thinking", "thinking": 5}]}),
            ),
            extract_row("contentString", json!({"content": "hi"})),
            extract_row("emptyObject", json!({})),
            extract_row("nullDelta", json!(null)),
            extract_row("stringDelta", json!("s")),
            extract_row("numberDelta", json!(5)),
            extract_row("arrayDelta", json!([1])),
        ]),
    );

    // --- liftReasoningAliases ----------------------------------------------
    out.insert(
        "liftReasoningAliases".into(),
        Value::Array(vec![
            lift_row("nullDelta", json!(null)),
            lift_row("stringDelta", json!("s")),
            lift_row("numberDelta", json!(5)),
            lift_row("arrayDelta", json!([1])),
            lift_row("hasReasoningContent", json!({"reasoning_content": "abc"})),
            lift_row("noReasoning", json!({"content": "hi"})),
            lift_row("emptyObject", json!({})),
            lift_row("addsKeyLast", json!({"a": 1, "reasoning": "y"})),
            lift_row(
                "replacesEmptyInPlace",
                json!({"reasoning_content": "", "reasoning": "x"}),
            ),
            lift_row(
                "detailsAdded",
                json!({"id": "c1", "reasoning_details": [{"text": "r"}]}),
            ),
        ]),
    );

    // --- extractTextContent (borrowed from formats/gemini.js) ---------------
    out.insert(
        "extractTextContent".into(),
        Value::Array(vec![
            json!({"name": "string", "content": "plain", "separator": "", "text": extract_text_content(&json!("plain"), "")}),
            json!({"name": "joined", "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}], "separator": "-", "text": extract_text_content(&json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]), "-")}),
            json!({"name": "numberText", "content": [{"type": "text", "text": 5}], "separator": "", "text": extract_text_content(&json!([{"type": "text", "text": 5}]), "")}),
            json!({"name": "objectText", "content": [{"type": "text", "text": {}}], "separator": "", "text": extract_text_content(&json!([{"type": "text", "text": {}}]), "")}),
            json!({"name": "skipsNonText", "content": [{"type": "image", "text": "z"}], "separator": "", "text": extract_text_content(&json!([{"type": "image", "text": "z"}]), "")}),
            json!({"name": "null", "content": null, "separator": "", "text": extract_text_content(&json!(null), "")}),
        ]),
    );

    // --- concerns/message.js -----------------------------------------------
    let strip_cases: Vec<(&str, &str)> = vec![
        ("plain", "hello"),
        ("exactHeaderOnly", "x-anthropic-billing-header: abc"),
        (
            "headerNewlineRest",
            "x-anthropic-billing-header: abc\nRest of system",
        ),
        ("headerCrLfRest", "x-anthropic-billing-header: abc\r\nRest"),
        ("headerLoneCr", "x-anthropic-billing-header: abc\rRest"),
        ("uppercase", "X-ANTHROPIC-BILLING-HEADER: abc\nREST"),
        ("mixedCase", "x-Anthropic-Billing-Header: abc\nrest"),
        ("notAtStart", "prefix x-anthropic-billing-header: abc\n"),
        ("noSpaceAfterColon", "x-anthropic-billing-header:abc\nrest"),
        ("emptyValue", "x-anthropic-billing-header:\nrest"),
        ("crInsideValue", "x-anthropic-billing-header: a\rb\r\nrest"),
        (
            "twoHeaders",
            "x-anthropic-billing-header: a\nx-anthropic-billing-header: b\nrest",
        ),
        ("empty", ""),
        ("justNewline", "\n"),
        ("trailingSpaces", "x-anthropic-billing-header:   \nX"),
        ("unicodeValue", "x-anthropic-billing-header: héllo😀\nrest"),
        ("similarPrefix", "x-anthropic-billing: a\nrest"),
    ];
    out.insert(
        "stripAnthropicBillingHeader".into(),
        Value::Array(
            strip_cases
                .iter()
                .map(|(name, text)| {
                    json!({
                        "name": name,
                        "text": text,
                        "result": strip_anthropic_billing_header(text),
                    })
                })
                .collect(),
        ),
    );
    out.insert(
        "stripNonString".into(),
        json!({
            "null": strip_anthropic_billing_header_value(&Value::Null),
            "number": strip_anthropic_billing_header_value(&json!(5)),
            "bool": strip_anthropic_billing_header_value(&json!(true)),
            "array": strip_anthropic_billing_header_value(&json!(["x"])),
        }),
    );

    let collapse_cases: Vec<(&str, Value, Option<Value>)> = vec![
        ("emptyArray", json!([]), None),
        ("oneText", json!([{"type": "text", "text": "hi"}]), None),
        ("oneTextMissingText", json!([{"type": "text"}]), None),
        ("oneTextZero", json!([{"type": "text", "text": 0}]), None),
        (
            "oneTextFalse",
            json!([{"type": "text", "text": false}]),
            None,
        ),
        (
            "oneTextArray",
            json!([{"type": "text", "text": ["a"]}]),
            None,
        ),
        (
            "twoText",
            json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]),
            None,
        ),
        ("oneImage", json!([{"type": "image_url"}]), None),
        ("stringInput", json!("abc"), None),
        ("numberInput", json!(5), None),
        ("nullInput", json!(null), None),
        ("emptyObject", json!({}), None),
        (
            "preserveObjectTruthy",
            json!([{"type": "text", "text": "hi", "cache_control": {}}]),
            Some(json!({"preserveCacheControl": true})),
        ),
        (
            "preserveArrayTruthy",
            json!([{"type": "text", "text": "ok", "cache_control": []}]),
            Some(json!({"preserveCacheControl": true})),
        ),
        (
            "preserveStringTruthy",
            json!([{"type": "text", "text": "ok", "cache_control": "x"}]),
            Some(json!({"preserveCacheControl": true})),
        ),
        (
            "preserveNullFalsy",
            json!([{"type": "text", "text": "hi", "cache_control": null}]),
            Some(json!({"preserveCacheControl": true})),
        ),
        (
            "preserveFalseFalsy",
            json!([{"type": "text", "text": "hi", "cache_control": false}]),
            Some(json!({"preserveCacheControl": true})),
        ),
        (
            "preserveZeroFalsy",
            json!([{"type": "text", "text": "hi", "cache_control": 0}]),
            Some(json!({"preserveCacheControl": true})),
        ),
        (
            "preserveEmptyStringFalsy",
            json!([{"type": "text", "text": "ok", "cache_control": ""}]),
            Some(json!({"preserveCacheControl": true})),
        ),
        (
            "preserveButNoCacheControl",
            json!([{"type": "text", "text": "hi"}]),
            Some(json!({"preserveCacheControl": true})),
        ),
        (
            "optTruthyNonBool",
            json!([{"type": "text", "text": "hi", "cache_control": {}}]),
            Some(json!({"preserveCacheControl": "yes"})),
        ),
        (
            "optFalse",
            json!([{"type": "text", "text": "hi", "cache_control": {}}]),
            Some(json!({"preserveCacheControl": false})),
        ),
        (
            "optUndefined",
            json!([{"type": "text", "text": "hi", "cache_control": {}}]),
            Some(json!({"preserveCacheControl": null})),
        ),
        (
            "optAbsent",
            json!([{"type": "text", "text": "hi", "cache_control": {}}]),
            None,
        ),
    ];
    out.insert(
        "collapseTextParts".into(),
        Value::Array(
            collapse_cases
                .iter()
                .map(|(name, parts, opts)| {
                    let preserve = opts
                        .as_ref()
                        .and_then(|o| o.as_object())
                        .and_then(|o| o.get("preserveCacheControl"));
                    let collapsed = collapse_text_parts(parts, preserve);
                    // `parts[0].text` missing in JS is `undefined`, which has no
                    // JSON form. `present` carries that distinction rather than
                    // letting `null` stand in for it.
                    let (changed, value) = match collapsed {
                        CollapsedParts::Text(v) => (true, v),
                        CollapsedParts::Unchanged => (false, None),
                    };
                    json!({
                        "name": name,
                        "parts": parts,
                        "preserveCacheControl": preserve,
                        "changed": changed,
                        "present": value.is_some(),
                        "value": value,
                    })
                })
                .collect(),
        ),
    );

    // --- concerns/thinking.js ----------------------------------------------
    out.insert(
        "effortLevels".into(),
        serde_json::to_value(EFFORT_LEVELS).expect("array"),
    );
    out.insert(
        "levelToBudget".into(),
        Value::Array(LEVEL_TO_BUDGET.iter().map(|(k, v)| json!([k, v])).collect()),
    );

    // Every coercion shape the four functions treat differently.
    let probes: Vec<Value> = vec![
        json!("none"),
        json!("minimal"),
        json!("low"),
        json!("medium"),
        json!("high"),
        json!("xhigh"),
        json!("max"),
        json!("HIGH"),
        json!("High"),
        json!(" high "),
        json!(" max "),
        json!("off"),
        json!("constructor"),
        json!("__proto__"),
        json!("toString"),
        json!("valueOf"),
        json!(null),
        json!(0),
        json!(""),
        json!("  "),
        json!(false),
        json!(true),
        json!([]),
        json!([0]),
        json!([9000]),
        json!([[3]]),
        json!([1, 2]),
        json!({}),
        json!(5),
        json!("8192"),
        json!("0x10"),
        json!("012"),
        json!("12px"),
        json!("Infinity"),
        json!("-Infinity"),
        json!(" 2000 "),
        json!(768),
        json!(769),
        json!(2048),
        json!(2049),
        json!(4096),
        json!(4097),
        json!(16384),
        json!(16385),
        json!(28672),
        json!(28673),
        json!(80384),
        json!(80385),
        json!(128000),
        json!(-1),
        json!(1e-7),
        json!(2e21),
    ];

    let probe_rows: Vec<Value> = probes
        .iter()
        .map(|v| {
            json!({
                "input": v,
                "effortToBudget": effort_to_budget(v),
                "effortToThinkingLevel": effort_to_thinking_level(v),
                "budgetToLevel": budget_to_level(v),
                "budgetToEffort": budget_to_effort(v),
            })
        })
        .collect();
    out.insert("thinking".into(), Value::Array(probe_rows));

    // Prototype names are the recorded deviation: JS returns a function/object,
    // Rust returns None. Emitted separately so the crosscheck asserts the
    // DIFFERENCE rather than comparing them as if they agreed.
    out.insert(
        "thinkingPrototypeDeviation".into(),
        Value::Array(
            // Measured: only these two reach an inherited value that is not
            // `undefined`. `toString`/`valueOf`/`hasOwnProperty` are inherited
            // too, but `LEVEL_TO_BUDGET.toString` is `undefined` because the
            // literal's own prototype is Object.prototype and those live there
            // *and* the source's `!effort` guard does not stop them — they come
            // back `undefined`, exactly like Rust's `None`. Only `constructor`
            // (a function) and `__proto__` (an object) actually differ.
            ["constructor", "__proto__"]
                .iter()
                .map(|name| {
                    json!({
                        "name": name,
                        "rust": effort_to_budget(&json!(name)),
                    })
                })
                .collect(),
        ),
    );

    // --- concerns/thinkingUnified.js — Group A ------------------------------
    let suffix_probes: Vec<Value> = [
        json!("claude(high)"),
        json!("claude"),
        json!("claude(high)  "),
        json!(" claude(high) "),
        json!("a(b)(c)"),
        json!("x()"),
        json!("x(a)b"),
        json!("(high)"),
        json!(""),
        json!(null),
        json!(5),
        json!("m(HIGH)"),
        json!("m( none )"),
        json!("m(off)"),
        json!("m(auto)"),
        json!("m(ultra)"),
        json!("m(8192)"),
        json!("m(007)"),
        json!("m(1e3)"),
        json!("m(bogus)"),
        json!("m()"),
        json!("m(xhigh)"),
        json!("m(minimal))"),
        json!("  m(high)"),
    ]
    .into_iter()
    .collect();
    out.insert(
        "suffix".into(),
        Value::Array(
            suffix_probes
                .iter()
                .map(|m| {
                    let parsed = parse_suffix(m);
                    json!({
                        "model": m,
                        "stripped": strip_thinking_suffix(m),
                        "cleanModel": parsed.clean_model,
                        "override": override_to_json(&parsed.override_),
                    })
                })
                .collect(),
        ),
    );

    // Prototype names: the recorded deviation (ADR-030/031). JS returns a real
    // override here; Rust returns null. Asserted as a difference, not a match.
    out.insert(
        "suffixPrototypeDeviation".into(),
        Value::Array(
            ["constructor", "__proto__", "toString", "valueOf"]
                .iter()
                .map(|name| {
                    let m = json!(format!("m({name})"));
                    json!({
                        "model": m,
                        "override": override_to_json(&parse_suffix(&m).override_),
                    })
                })
                .collect(),
        ),
    );

    let extract_probes: Vec<Value> = vec![
        json!(null),
        json!("x"),
        json!([]),
        json!({}),
        json!({"output_config": {"effort": "none"}}),
        json!({"output_config": {"effort": "AUTO"}}),
        json!({"output_config": {"effort": "high"}}),
        json!({"output_config": {"effort": ""}}),
        json!({"output_config": {"effort": 5}}),
        json!({"output_config": "high"}),
        json!({"output_config": {"effort": "high"}, "reasoning_effort": "low"}),
        json!({"output_config": {"effort": ""}, "reasoning_effort": "low"}),
        json!({"reasoning_effort": "max"}),
        json!({"reasoning": {"effort": "low"}}),
        json!({"reasoning_effort": "high", "reasoning": {"effort": "low"}}),
        json!({"reasoning_effort": "", "reasoning": {"effort": "low"}}),
        json!({"reasoning_effort": null, "reasoning": {"effort": "low"}}),
        json!({"reasoning": [{"effort": "low"}]}),
        json!({"reasoning": "high"}),
        json!({"thinking": {"type": "disabled"}}),
        json!({"thinking": {"type": "enabled", "budget_tokens": 5000}}),
        json!({"thinking": {"type": "enabled"}}),
        json!({"thinking": {"type": "enabled", "budget_tokens": "5000"}}),
        json!({"thinking": {"type": "enabled", "budget_tokens": 0}}),
        json!({"thinking": {"type": "enabled", "budget_tokens": -5}}),
        json!({"thinking": {"type": "enabled", "budget_tokens": 0.5}}),
        json!({"thinking": {"type": "adaptive", "budget_tokens": 3000}}),
        json!({"thinking": {"type": "ENABLED", "budget_tokens": 5000}}),
        json!({"thinking": null}),
        json!({"thinkingConfig": {"thinkingLevel": "HIGH"}}),
        json!({"thinkingConfig": {"thinkingLevel": 5}}),
        json!({"thinkingConfig": {"thinkingLevel": ""}}),
        json!({"thinkingConfig": {"thinkingLevel": "HIGH", "thinkingBudget": 4096}}),
        json!({"thinkingConfig": {"thinkingBudget": 0}}),
        json!({"thinkingConfig": {"thinkingBudget": -1}}),
        json!({"thinkingConfig": {"thinkingBudget": "4096"}}),
        json!({"thinkingConfig": {"thinkingBudget": "abc"}}),
        json!({"thinkingConfig": {}}),
        json!({"generationConfig": {"thinkingConfig": {"thinkingBudget": 2048}}}),
        json!({"request": {"generationConfig": {"thinkingConfig": {"thinkingBudget": 2048}}}}),
        json!({"request": "x", "generationConfig": {"thinkingConfig": {"thinkingBudget": 9}}}),
        json!({"enable_thinking": false}),
        json!({"enable_thinking": true}),
        json!({"enable_thinking": true, "thinking_budget": 3000}),
        json!({"enable_thinking": true, "thinking_budget": -1}),
        json!({"enable_thinking": 0}),
        json!({"enable_thinking": 1}),
    ];
    out.insert(
        "extractThinking".into(),
        Value::Array(
            extract_probes
                .iter()
                .map(|b| {
                    json!({
                        "body": b,
                        "config": extract_thinking(b).map(|c| c.to_json()),
                    })
                })
                .collect(),
        ),
    );

    let capture_probes: Vec<Value> = vec![
        json!(null),
        json!({"output_config": {"effort": "high"}, "reasoning_effort": "high"}),
        json!({"output_config": {"effort": "high"}, "reasoning": {"summary": "auto"}}),
        json!({"output_config": {"effort": "high"}, "reasoning": {"summary": "none"}}),
        json!({"output_config": {"effort": "high"}, "reasoning": {"summary": ""}}),
        json!({"output_config": {"effort": "high"}, "reasoning": {"summary": 5}}),
        json!({"thinking": {"type": "enabled", "budget_tokens": 5000}, "reasoning": {"summary": "auto"}}),
        json!({"thinking": {"type": "enabled", "budget_tokens": 5000}}),
        json!({"thinking": {"type": "enabled", "budget_tokens": 8192}}),
        json!({"output_config": {"effort": "auto"}, "reasoning_effort": "high"}),
        json!({"output_config": {"effort": "none"}, "reasoning_effort": "high"}),
        json!({"reasoning": [{"summary": "auto"}]}),
        json!({"reasoning_effort": "high"}),
        json!({"reasoning": {"effort": "high"}, "reasoning_effort": 5}),
    ];
    out.insert(
        "captureThinking".into(),
        Value::Array(
            capture_probes
                .iter()
                .map(|b| {
                    let cfg = capture_thinking(b);
                    json!({
                        "body": b,
                        "json": cfg.as_ref().map(|c| {
                            serde_json::to_string(&c.to_json()).expect("serialise")
                        }),
                    })
                })
                .collect(),
        ),
    );

    // --- maxTokens.js ------------------------------------------------------
    let max_token_bodies: Vec<Value> = vec![
        json!({}),
        json!({"max_tokens": 0}),
        json!({"max_tokens": null}),
        json!({"max_tokens": 100}),
        json!({"max_tokens": 100, "tools": [{}]}),
        json!({"max_tokens": 100, "tools": []}),
        json!({"max_tokens": 100, "tools": "str"}),
        json!({"max_tokens": 1000, "thinking": {"budget_tokens": 2000}}),
        json!({"max_tokens": 2000, "thinking": {"budget_tokens": 2000}}),
        json!({"max_tokens": 5000, "thinking": {"budget_tokens": 0}}),
        json!({"max_tokens": 5000, "thinking": {"budget_tokens": null}}),
        json!({"max_tokens": 5000, "thinking": {"budget_tokens": ""}}),
        json!({"max_tokens": 1000, "thinking": {"budget_tokens": 70000}}),
        json!({"max_tokens": 999999}),
        json!({"max_tokens": 100, "tools": [{}]}),
        json!({"max_tokens": 63999, "tools": [{}, {}], "thinking": {"budget_tokens": 30000}}),
        json!({"max_tokens": 32000}),
        json!({"max_tokens": 31999, "tools": [{}]}),
        json!({"thinking": {"budget_tokens": 80000}}),
        json!({"max_tokens": "5000"}),
    ];
    let ceilings: [i64; 2] = [64000, 1000];
    out.insert(
        "maxTokens".into(),
        json!({
            "bodies": max_token_bodies,
            "default": max_token_bodies
                .iter()
                .map(|b| json!(schema_translator::concerns::max_tokens::adjust_max_tokens_default(b)))
                .collect::<Vec<_>>(),
            "withCeiling": max_token_bodies
                .iter()
                .map(|b| ceilings
                    .iter()
                    .map(|c| json!(schema_translator::concerns::max_tokens::adjust_max_tokens(b, *c)))
                    .collect::<Vec<_>>())
                .collect::<Vec<_>>(),
        }),
    );

    // --- concerns/image.js (pure part) -------------------------------------
    let data_uri_inputs: Vec<Value> = vec![
        json!("data:image/png;base64,QUJD"),
        json!("data:image/png;base64,"),
        json!("data:;base64,QUJD"),
        json!("data:image/png,QUJD"),
        json!("data:image/png;base64,AA\nBB"),
        json!("data:a/b;param;base64,xx"),
        json!("data:image/png;base64,QUJD "),
        json!("data:image/png;BASE64,xx"),
        json!("https://x/y.png"),
        json!(""),
        Value::Null,
        json!(5),
        json!("data:image/svg+xml;base64,PHN2Zz4="),
        json!("data:image/png;base64,QUJD\n"),
    ];
    let encoded: Vec<String> = vec![
        schema_translator::concerns::image::encode_data_uri("image/png", "QUJD"),
        schema_translator::concerns::image::encode_data_uri("", ""),
        schema_translator::concerns::image::encode_data_uri("a;b", "x,y"),
    ];
    let parsed: Vec<Value> = data_uri_inputs
        .iter()
        .map(|v| {
            let out = schema_translator::concerns::image::parse_data_uri(v.as_str());
            match out {
                Some((mime, b64)) => json!({ "mimeType": mime, "base64": b64 }),
                None => Value::Null,
            }
        })
        .collect();

    let ip_inputs: Vec<&str> = vec![
        "",
        "::1",
        "fc00::1",
        "fd12::1",
        "fe80::1",
        "2001:4860:4860::8888",
        "::ffff:127.0.0.1",
        "::ffff:8.8.8.8",
        "::ffff:10.1.2.3",
        "10.0.0.1",
        "10.255.255.255",
        "127.0.0.1",
        "0.0.0.0",
        "0.1.2.3",
        "172.15.0.1",
        "172.16.0.0",
        "172.31.255.255",
        "172.32.0.1",
        "192.168.0.1",
        "192.169.0.1",
        "169.254.169.254",
        "169.255.0.1",
        "100.63.0.1",
        "100.64.0.1",
        "100.127.255.255",
        "100.128.0.1",
        "8.8.8.8",
        "1.1.1.1",
        "not-an-ip",
        "1.2.3",
        "1.2.3.4.5",
        "1.2.3.a",
        " 10.0.0.1",
        "010.0.0.1",
        "+10.0.0.1",
        "-10.0.0.1",
        "1.2.3.4x",
        "abc.def.ghi.jkl",
        "1..2.3",
        "::",
        "fca",
        "FC00::1",
    ];
    let private_ips: Vec<bool> = ip_inputs
        .iter()
        .map(|ip| schema_translator::concerns::image::is_private_ip(ip))
        .collect();

    let mime_inputs: Vec<Value> = vec![
        json!([0x89, 0x50, 0x4e, 0x47, 0x00]),
        json!([0xff, 0xd8, 0xff]),
        json!([0x47, 0x49, 0x46, 0x38]),
        json!([0x42, 0x4d, 0x00]),
        json!([0x52, 0x49, 0x46, 0x46, 0, 0, 0, 0, 0x57, 0x45, 0x42, 0x50]),
        json!([0x52, 0x49, 0x46, 0x46, 0, 0, 0, 0, 0x57, 0x41, 0x56, 0x45]),
        json!([0x52, 0x49, 0x46, 0x46]),
        json!([0x89, 0x50]),
        json!([0x47, 0x49, 0x46, 0x39]),
        json!([]),
        json!([0, 0, 0, 0]),
    ];
    let detected: Vec<Value> = mime_inputs
        .iter()
        .map(|bytes| {
            let buf: Vec<u8> = bytes
                .as_array()
                .expect("array")
                .iter()
                .map(|b| b.as_u64().expect("byte") as u8)
                .collect();
            match schema_translator::concerns::image::detect_image_mime(&buf) {
                Some(m) => json!(m),
                None => Value::Null,
            }
        })
        .collect();

    out.insert(
        "imagePure".into(),
        json!({
            "encoded": encoded,
            "dataUriInputs": data_uri_inputs,
            "parsed": parsed,
            "ipInputs": ip_inputs,
            "privateIps": private_ips,
            "mimeInputs": mime_inputs,
            "detected": detected,
        }),
    );

    // --- concerns/image_fetch.js -------------------------------------------
    // Each case is the resolver answer plus the HTTP response the JS stub will
    // produce; the Rust side drives an `ImageTransport` returning the same bytes.
    let fetch_cases: Vec<Value> = vec![
        json!({"url": "https://e.com/a.png", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [0x89, 0x50, 0x4e, 0x47, 0x00]}),
        json!({"url": "not-a-url", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [1]}),
        json!({"url": "ftp://e.com/a", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [1]}),
        json!({"url": "http://localhost/a.png", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [1]}),
        json!({"url": "https://e.com/a.png", "dns": null, "body": [1]}),
        json!({"url": "https://e.com/a.png", "dns": [], "body": [1]}),
        json!({"url": "https://e.com/a.png", "dns": [{"address": "10.0.0.5", "family": 4}], "body": [1]}),
        json!({"url": "https://e.com/a.png", "dns": [{"address": "93.184.216.34", "family": 4}, {"address": "fd00::1", "family": 6}], "body": [1]}),
        json!({"url": "https://e.com/a.png", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [], "http": "status"}),
        json!({"url": "https://e.com/a.png", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [], "http": "throw"}),
        json!({"url": "https://e.com/a.png", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [], "http": "ok-empty"}),
        json!({"url": "https://e.com/a.png", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [0xff, 0xd8, 0xff, 0x00]}),
        json!({"url": "https://e.com/a.png", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [0x3c, 0x68, 0x74, 0x6d, 0x6c, 0x3e]}),
        json!({"url": "https://e.com/a.png", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [0x89, 0x50, 0x4e, 0x47, 0x00], "maxBytes": 5}),
        json!({"url": "https://e.com/a.png", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [0x89, 0x50, 0x4e, 0x47, 0x00], "maxBytes": 4}),
        json!({"url": "https://e.com/a.png", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [0x52, 0x49, 0x46, 0x46, 0, 0, 0, 0, 0x57, 0x45, 0x42, 0x50], "chunk": 4}),
        json!({"url": "http://User:Pw@Example.COM:8080/x?y#z", "dns": [{"address": "93.184.216.34", "family": 4}], "body": [0x42, 0x4d, 0x00]}),
    ];

    struct Stub(Vec<u8>, bool);
    impl schema_translator::concerns::image_fetch::ImageTransport for Stub {
        fn fetch(
            &self,
            _r: &schema_translator::concerns::image_fetch::FetchRequest,
        ) -> Option<Vec<u8>> {
            if self.1 {
                None
            } else {
                Some(self.0.clone())
            }
        }
    }

    let fetch_results: Vec<Value> = fetch_cases
        .iter()
        .map(|c| {
            use schema_translator::concerns::image_fetch::{fetch_image_as_base64, PinnedAddress};
            let records: Option<Vec<PinnedAddress>> = match c.get("dns") {
                None | Some(Value::Null) => None,
                Some(Value::Array(items)) => Some(
                    items
                        .iter()
                        .map(|r| PinnedAddress {
                            address: r["address"].as_str().unwrap_or_default().to_string(),
                            family: r["family"].as_u64().unwrap_or(4) as u8,
                        })
                        .collect(),
                ),
                _ => None,
            };
            let body: Vec<u8> = c
                .get("body")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|b| b.as_u64().unwrap_or(0) as u8).collect())
                .unwrap_or_default();
            let http_fails = c.get("http").is_some();
            let max_bytes = c.get("maxBytes").and_then(Value::as_i64);
            let transport = Stub(body, http_fails);
            match fetch_image_as_base64(
                &transport,
                c.get("url").and_then(Value::as_str),
                records.as_deref(),
                None,
                max_bytes,
            ) {
                Ok(image) => json!({ "url": image.url, "mimeType": image.mime_type }),
                Err(_) => Value::Null,
            }
        })
        .collect();

    out.insert(
        "imageFetch".into(),
        json!({ "cases": fetch_cases, "results": fetch_results }),
    );

    // --- stripUnsupportedParams (ADR-059) ----------------------------------
    let strip_cases: Vec<(&str, &str, Value)> = vec![
        (
            "anthropic",
            "claude-sonnet-4.6",
            json!({"temperature": 0.5, "x": 1}),
        ),
        ("github", "gpt-5.4", json!({"temperature": 1})),
        ("github", "gpt-5.3", json!({"temperature": 1})),
        (
            "github",
            "claude-3.5-sonnet",
            json!({"thinking": 1, "reasoning_effort": "x", "keep": 2}),
        ),
        (
            "github",
            "claude-opus-4.6",
            json!({"thinking": 1, "reasoning_effort": "x"}),
        ),
        ("github", "claude-SONNET-4.6", json!({"thinking": 1})),
        (
            "nvidia",
            "any",
            json!({
                "messages": [
                    {"role": "assistant", "reasoning": "r", "keep": 1},
                    {"role": "user", "reasoning": "kept"},
                    {"role": "assistant", "reasoning": "a", "reasoning_content": "b"},
                    {"role": "assistant", "reasoning": "a", "reasoning_content": "  "},
                    {"role": "assistant", "reasoning": "a", "reasoning_content": null},
                    null,
                    {"role": "assistant", "reasoning": "a"},
                ],
                "client_metadata": 1,
                "custom_field": 2,
                "user_id": 3,
                "keep": 4,
            }),
        ),
        (
            "groq",
            "llama",
            json!({"messages": [{"role": "assistant", "reasoning": "r", "reasoning_content": "c", "reasoning_details": "d"}]}),
        ),
        (
            "mistral",
            "x",
            json!({"messages": [{"role": "assistant", "reasoning": "r"}]}),
        ),
        (
            "cerebras",
            "x",
            json!({"messages": [{"role": "assistant", "reasoning_details": "d"}]}),
        ),
        ("openai", "gpt-5.5", json!({"max_tokens": 10})),
        (
            "openai",
            "gpt-5.5",
            json!({"max_tokens": 10, "max_completion_tokens": 5}),
        ),
        ("openai", "gpt-5.5", json!({"max_tokens": null})),
        (
            "cloudflare-ai",
            "@cf/meta/llama",
            json!({"messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "a"},
                    {"type": "image_url", "image_url": {"url": "u"}},
                    {"type": "text", "text": "b"},
                    {"type": "text", "text": 5},
                ]},
                {"role": "system", "content": "plain"},
                {"role": "user", "content": {"not": "array"}},
                {"role": "user", "content": []},
                null,
            ]}),
        ),
        (
            "volcengine-ark",
            "kimi-k2.7-code",
            json!({"max_tokens": 999_999, "max_completion_tokens": 1, "max_output_tokens": 40000}),
        ),
        ("volcengine-ark", "glm-5", json!({"max_tokens": 999_999})),
        (
            "opencode-go",
            "deepseek-v4",
            json!({"response_format": {"type": "json_object"}, "keep": 1}),
        ),
        (
            "opencode-go",
            "glm-5",
            json!({"response_format": {"type": "json_object"}}),
        ),
        ("openai", "", json!({"max_tokens": 1})),
        ("other", "claude-x", json!({"temperature": 1})),
        ("", "claude-x", json!({"temperature": 1})),
    ];
    let strip_results: Vec<Value> = strip_cases
        .iter()
        .map(|(provider, model, body)| {
            let mut body = body.clone();
            strip_unsupported_params(provider, model, &mut body);
            body
        })
        .collect();
    out.insert(
        "strip".into(),
        json!({
            "cases": strip_cases
                .iter()
                .map(|(provider, model, body)| json!({"provider": provider, "model": model, "body": body}))
                .collect::<Vec<_>>(),
            "results": strip_results,
        }),
    );

    println!(
        "{}",
        serde_json::to_string(&Value::Object(out)).expect("serialise")
    );
}

/// `override` as `parseSuffix` returns it, with the key order the JS uses:
/// `{mode}` / `{mode, level}` / `{mode, budget}`.
fn override_to_json(o: &Option<ThinkingOverride>) -> Value {
    match o {
        None => Value::Null,
        Some(ThinkingOverride::None) => json!({"mode": "none"}),
        Some(ThinkingOverride::Auto) => json!({"mode": "auto"}),
        Some(ThinkingOverride::Level(level)) => json!({"mode": "level", "level": level}),
        Some(ThinkingOverride::Budget(budget)) => json!({"mode": "budget", "budget": budget}),
    }
}
