//! JSON harness for `tests/compat/tool-call-crosscheck.mjs`.
//!
//!   cargo run -q -p tool-call-core --example emit
//!   cargo run -q -p tool-call-core --example emit -- <subcommand> <args...>
//!
//! Subcommands (`gen-id`, `ids`, `results`, `claude-type`, `should-claude-type`)
//! answer one case each, so the crosscheck can probe values its own case list
//! does not carry.

use serde_json::{json, Value};
use tool_call_core::{
    default_claude_tool_type, ensure_tool_call_ids, fix_missing_tool_responses,
    generate_tool_call_id, get_tool_call_ids, has_tool_results, should_default_claude_tool_type,
};

fn parse(raw: &str) -> Value {
    serde_json::from_str(raw).expect("argument must be JSON")
}

fn one(args: &[String]) -> Value {
    match args.first().map(String::as_str) {
        Some("gen-id") if args.len() == 4 => {
            let msg: i64 = args[1].parse().expect("msg index must be an integer");
            let tc: i64 = args[2].parse().expect("tc index must be an integer");
            json!(generate_tool_call_id(msg, tc, &args[3]))
        }
        Some("ids") if args.len() == 2 => json!(get_tool_call_ids(&parse(&args[1]))),
        Some("results") if args.len() == 3 => {
            let ids = parse(&args[2]);
            let ids = ids.as_array().cloned().expect("ids must be a JSON array");
            json!(has_tool_results(&parse(&args[1]), &ids))
        }
        Some("claude-type") if args.len() == 2 => default_claude_tool_type(&parse(&args[1])),
        Some("should-claude-type") if args.len() == 5 => json!(should_default_claude_tool_type(
            &args[1],
            &args[2],
            &parse(&args[3]),
            &parse(&args[4])
        )),
        Some("ensure-ids") if args.len() == 2 => {
            let mut body = parse(&args[1]);
            ensure_tool_call_ids(&mut body);
            body
        }
        Some("fix-missing") if args.len() == 2 => {
            let mut body = parse(&args[1]);
            fix_missing_tool_responses(&mut body);
            body
        }
        _ => {
            eprintln!("usage: emit [gen-id <msg> <tc> <name> | ids <msg> | results <msg> <ids> | claude-type <tools> | should-claude-type <provider> <fmt> <tools> <providers>]");
            std::process::exit(64)
        }
    }
}

fn all() -> Value {
    // (msg, tc, name)
    let ids: Vec<Value> = [
        (0i64, 0i64, ""),
        (1, 2, "bash"),
        (1, 2, ""),
        (1, 2, "a.b c/d"),
        (1, 2, "ñ"),
        (1, 7, "_-"),
        (-1, -2, "t"),
        (12, 34, "a  b"),
    ]
    .iter()
    .map(|(msg, tc, name)| {
        json!({
            "msg": msg, "tc": tc, "name": name,
            "result": generate_tool_call_id(*msg, *tc, name),
        })
    })
    .collect();

    let messages: [(&str, Value); 9] = [
        ("user", json!({"role": "user"})),
        ("assistant-empty", json!({"role": "assistant"})),
        (
            "openai-ids",
            json!({"role": "assistant", "tool_calls": [{"id": "a"}, {}, {"id": ""}, {"id": null}]}),
        ),
        (
            "claude-ids",
            json!({"role": "assistant", "content": [{"type": "tool_use", "id": "x"}, {"type": "text", "id": "y"}]}),
        ),
        (
            "both",
            json!({"role": "assistant", "tool_calls": [{"id": "a"}], "content": [{"type": "tool_use", "id": "b"}]}),
        ),
        (
            "numeric-id",
            json!({"role": "assistant", "tool_calls": [{"id": 123}]}),
        ),
        (
            "bool-id",
            json!({"role": "assistant", "tool_calls": [{"id": true}]}),
        ),
        (
            "tool-calls-not-array",
            json!({"role": "assistant", "tool_calls": "x"}),
        ),
        (
            "content-string",
            json!({"role": "assistant", "content": "str"}),
        ),
    ];
    let id_cases: Vec<Value> = messages
        .iter()
        .map(|(name, msg)| json!({ "name": name, "msg": msg, "result": get_tool_call_ids(msg) }))
        .collect();

    let result_cases: Vec<Value> = [
        (
            "tool-match",
            json!({"role": "tool", "tool_call_id": "a"}),
            json!(["a"]),
        ),
        (
            "tool-empty-id",
            json!({"role": "tool", "tool_call_id": ""}),
            json!(["a"]),
        ),
        ("tool-no-id", json!({"role": "tool"}), json!(["a"])),
        (
            "empty-ids",
            json!({"role": "tool", "tool_call_id": "a"}),
            json!([]),
        ),
        (
            "claude-result",
            json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "a"}]}),
            json!(["a"]),
        ),
        (
            "claude-miss",
            json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "b"}]}),
            json!(["a"]),
        ),
        ("null-msg", Value::Null, json!(["a"])),
        (
            "string-vs-number",
            json!({"role": "tool", "tool_call_id": "1"}),
            json!([1]),
        ),
        (
            "number-match",
            json!({"role": "tool", "tool_call_id": 123}),
            json!([123]),
        ),
        (
            "multi-ids",
            json!({"role": "tool", "tool_call_id": "b"}),
            json!(["a", "b"]),
        ),
    ]
    .iter()
    .map(|(name, msg, ids)| {
        json!({
            "name": name, "msg": msg, "ids": ids,
            "result": has_tool_results(msg, ids.as_array().unwrap()),
        })
    })
    .collect();

    let claude_cases: Vec<Value> = [
        ("all-truthy", json!([{"type": "bash"}])),
        ("missing-type", json!([{"name": "x"}])),
        ("null-type", json!([{"type": null}])),
        ("empty-string-type", json!([{"type": ""}])),
        ("zero-type", json!([{"type": 0}])),
        ("false-type", json!([{"type": false}])),
        ("array-type", json!([{"type": []}])),
        ("object-type", json!([{"type": {"a": 1}}])),
        ("mixed", json!([{"type": "bash"}, {"name": "y"}, {"type": 0}])),
        ("array-element", json!([[1, 2]])),
        ("number-element", json!([123])),
        ("string-element", json!(["ab"])),
        ("null-element", json!([null])),
        ("non-array-null", Value::Null),
        ("non-array-string", json!("str")),
        ("non-array-object", json!({})),
        ("empty-array", json!([])),
    ]
    .iter()
    .map(|(name, tools)| json!({ "name": name, "tools": tools, "result": default_claude_tool_type(tools) }))
    .collect();

    let providers = json!({
        "minimax": {"quirks": {"requireClaudeToolType": true}},
        "other": {"quirks": {}},
        "plain": {},
        "nullquirks": {"quirks": null},
        "stringquirks": {"quirks": "x"},
        "falseflag": {"quirks": {"requireClaudeToolType": false}},
        "truthyflag": {"quirks": {"requireClaudeToolType": "yes"}},
    });
    let should_cases: Vec<Value> = [
        ("hit", "minimax", "claude", json!([{}]), providers.clone()),
        (
            "wrong-format",
            "minimax",
            "openai",
            json!([{}]),
            providers.clone(),
        ),
        (
            "uppercase-format",
            "minimax",
            "CLAUDE",
            json!([{}]),
            providers.clone(),
        ),
        (
            "other-provider",
            "other",
            "claude",
            json!([{}]),
            providers.clone(),
        ),
        (
            "no-quirks",
            "plain",
            "claude",
            json!([{}]),
            providers.clone(),
        ),
        (
            "missing-provider",
            "missing",
            "claude",
            json!([{}]),
            providers.clone(),
        ),
        (
            "null-quirks",
            "nullquirks",
            "claude",
            json!([{}]),
            providers.clone(),
        ),
        (
            "string-quirks",
            "stringquirks",
            "claude",
            json!([{}]),
            providers.clone(),
        ),
        (
            "false-flag",
            "falseflag",
            "claude",
            json!([{}]),
            providers.clone(),
        ),
        (
            "truthy-nonbool-flag",
            "truthyflag",
            "claude",
            json!([{}]),
            providers.clone(),
        ),
        (
            "empty-tools-hit",
            "minimax",
            "claude",
            json!([]),
            providers.clone(),
        ),
        (
            "null-tools",
            "minimax",
            "claude",
            Value::Null,
            providers.clone(),
        ),
        (
            "object-tools",
            "minimax",
            "claude",
            json!({}),
            providers.clone(),
        ),
        (
            "null-providers",
            "minimax",
            "claude",
            json!([{}]),
            Value::Null,
        ),
    ]
    .iter()
    .map(|(name, provider, fmt, tools, provs)| {
        json!({
            "name": name, "provider": provider, "format": fmt, "tools": tools,
            "providers": provs,
            "result": should_default_claude_tool_type(provider, fmt, tools, provs),
        })
    })
    .collect();

    json!({
        "ids": ids,
        "idCases": id_cases,
        "resultCases": result_cases,
        "claudeCases": claude_cases,
        "shouldCases": should_cases,
    })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = if args.is_empty() { all() } else { one(&args) };
    println!("{}", serde_json::to_string(&out).expect("serialise"));
}
