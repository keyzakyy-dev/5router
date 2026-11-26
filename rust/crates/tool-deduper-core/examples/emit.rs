//! Emits tool-deduper-core results for `tests/compat/tool-deduper-crosscheck.mjs`.
//! Every row carries its input so the crosscheck replays the same call in JS.
//!
//!   cargo run -q -p tool-deduper-core --example emit

use serde_json::{json, Map, Value};
use tool_deduper_core::*;

fn run(tools: &Value, opts: &Value) -> Value {
    let r = dedupe_tools(tools, opts);
    let mut m = Map::new();
    m.insert("tools".into(), r.tools);
    m.insert("stripped".into(), Value::Array(r.stripped));
    m.insert("messages".into(), r.messages.unwrap_or(Value::Null));
    Value::Object(m)
}

fn main() {
    let mut out = Map::new();

    let bash = json!({
        "name": "Bash",
        "description": "Run a shell command",
        "input_schema": {"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}
    });
    let mcp_exa = json!({"name": "mcp__exa__web_search_exa", "description": "search"});

    let cases: Vec<(&str, Value, Value)> = vec![
        // --- the 11 Vitest cases ------------------------------------------
        (
            "claudeExaDropsBuiltins",
            json!([mcp_exa, {"name": "WebSearch"}, {"name": "WebFetch"}, bash]),
            json!({"clientTool": "claude"}),
        ),
        (
            "nonClaudeKeepsBuiltins",
            json!([mcp_exa, {"name": "WebSearch"}]),
            json!({"clientTool": "codex"}),
        ),
        (
            "noOptsKeepsBuiltins",
            json!([mcp_exa, {"name": "WebSearch"}]),
            json!({}),
        ),
        (
            "deepseekKeepsFirst",
            json!([bash, {"name": "Bash", "description": "duplicate description"}]),
            json!({"model": "deepseek-v4-flash"}),
        ),
        (
            "deepseekSuffixStripped",
            json!([bash, {"name": "Bash", "description": "dup"}]),
            json!({"model": "deepseek-v4-flash(max)"}),
        ),
        (
            "deepseekThreeSameName",
            json!([bash, {"name": "Bash", "description": "d1"}, {"name": "Bash", "description": "d2"}]),
            json!({"model": "deepseek-v4-pro"}),
        ),
        (
            "deepseekFunctionShape",
            json!([
                {"type": "function", "function": {"name": "Bash", "description": "x"}},
                {"type": "function", "function": {"name": "Bash", "description": "y"}}
            ]),
            json!({"model": "deepseek-v4-flash"}),
        ),
        (
            "nonDeepseekUntouched",
            json!([bash, {"name": "Bash", "description": "dup"}]),
            json!({"model": "glm-5.2"}),
        ),
        (
            "noModelNoDedup",
            json!([bash, {"name": "Bash", "description": "dup"}]),
            json!({}),
        ),
        (
            "deepseekDistinctNames",
            json!([{"name": "Bash"}, {"name": "ReadFile"}]),
            json!({"model": "deepseek-v4-flash"}),
        ),
        (
            "claudeAndDeepseekUnion",
            json!([mcp_exa, {"name": "WebSearch"}, bash, {"name": "Bash", "description": "dup"}]),
            json!({"clientTool": "claude", "model": "deepseek-v4-flash"}),
        ),
        // --- rule table -----------------------------------------------------
        (
            "tavilyRule",
            json!([{"name": "mcp__tavily__tavily_search"}, {"name": "WebSearch"}, {"name": "mcp__workspace__web_fetch"}]),
            json!({"clientTool": "claude"}),
        ),
        (
            "browsermcpRule",
            json!([
                {"name": "mcp__browsermcp__navigate"},
                {"name": "mcp__Claude_in_Chrome__click"}
            ]),
            json!({"clientTool": "claude"}),
        ),
        (
            "browsermcpStripIsCaseSensitive",
            json!([
                {"name": "mcp__browsermcp__navigate"},
                {"name": "mcp__claude_in_chrome__click"}
            ]),
            json!({"clientTool": "claude"}),
        ),
        (
            "exaTriggerIsCaseSensitive",
            json!([{"name": "MCP__EXA__WEB_SEARCH_EXA"}, {"name": "WebSearch"}]),
            json!({"clientTool": "claude"}),
        ),
        (
            "tavilyTriggerDoesNotFireOnExaStrip",
            json!([{"name": "mcp__tavily__tavily_extract"}, {"name": "WebFetch"}]),
            json!({"clientTool": "claude"}),
        ),
        // --- names ----------------------------------------------------------
        (
            "emptyNamesNotDeduped",
            json!([{"name": ""}, {"name": ""}]),
            json!({"model": "deepseek-r1"}),
        ),
        (
            "missingNamesNotDeduped",
            json!([{}, {}]),
            json!({"model": "deepseek-r1"}),
        ),
        (
            "nameZeroFallsBackToFunction",
            json!([{"name": 0, "function": {"name": "X"}}, {"name": "X"}]),
            json!({"model": "deepseek-r1"}),
        ),
        (
            "numericNameDeduped",
            json!([{"name": 7}, {"name": 7}]),
            json!({"model": "deepseek-r1"}),
        ),
        (
            "numberVsStringNotEqual",
            json!([{"name": 7}, {"name": "7"}]),
            json!({"model": "deepseek-r1"}),
        ),
        (
            "numberNeverMatchesStringRule",
            json!([{"name": "mcp__exa__web_search_exa"}, {"name": 7}]),
            json!({"clientTool": "claude"}),
        ),
        // --- stripped order --------------------------------------------------
        (
            "dropThenStripWithDuplicates",
            json!([{"name": "mcp__exa__web_fetch_exa"}, {"name": "WebSearch"}, {"name": "WebSearch"}]),
            json!({"clientTool": "claude", "model": "deepseek-r1"}),
        ),
        // --- messages ---------------------------------------------------------
        (
            "referenceRemoved",
            json!([{"name": "mcp__exa__web_search_exa"}, {"name": "WebSearch"}]),
            json!({"clientTool": "claude", "messages": [
                {"content": [{"type": "tool_result", "content": [
                    {"type": "tool_reference", "tool_name": "WebSearch"},
                    {"type": "text", "text": "keep"}
                ]}]}
            ]}),
        ),
        (
            "referenceReplacedWithNote",
            json!([{"name": "mcp__exa__web_search_exa"}, {"name": "WebSearch"}, {"name": "WebFetch"}]),
            json!({"clientTool": "claude", "messages": [
                {"content": [{"type": "tool_result", "content": [
                    {"type": "tool_reference", "tool_name": "WebSearch"},
                    {"type": "tool_reference", "tool_name": "WebFetch"}
                ]}]}
            ]}),
        ),
        (
            "dedupeOnlyLeavesMessagesAlone",
            json!([{"name": "Bash"}, {"name": "Bash"}]),
            json!({"model": "deepseek-r1", "messages": [
                {"content": [{"type": "tool_result", "content": [
                    {"type": "tool_reference", "tool_name": "Bash"}
                ]}]}
            ]}),
        ),
        (
            "referenceWithoutToolNameIgnored",
            json!([{"name": "mcp__exa__web_search_exa"}, {"name": "WebSearch"}]),
            json!({"clientTool": "claude", "messages": [
                {"content": [{"type": "tool_result", "content": [{"type": "tool_reference"}]}]}
            ]}),
        ),
        (
            "nonToolResultBlockUntouched",
            json!([{"name": "mcp__exa__web_search_exa"}, {"name": "WebSearch"}]),
            json!({"clientTool": "claude", "messages": [
                {"content": [{"type": "text", "text": "hi"}]},
                {"content": "not an array"}
            ]}),
        ),
        // --- shapes ------------------------------------------------------------
        ("emptyTools", json!([]), json!({})),
        ("nullTools", Value::Null, json!({})),
        ("toolsIsObject", json!({"a": 1}), json!({})),
        (
            "toolsIsString",
            json!("xy"),
            json!({"model": "deepseek-r1"}),
        ),
    ];

    let rows: Vec<Value> = cases
        .iter()
        .map(|(name, tools, opts)| {
            let result = run(tools, opts);
            // The source reads `tools` back through opts.messages; the cleaned
            // value it would have written in place must equal ours.
            json!({
                "name": name,
                "tools": tools,
                "opts": opts,
                "out": result,
            })
        })
        .collect();
    out.insert("cases".into(), Value::Array(rows));

    println!("{}", Value::Object(out));
}
