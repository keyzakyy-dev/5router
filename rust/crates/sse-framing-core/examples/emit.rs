//! Emits `sse-framing-core` results as JSON for
//! `tests/compat/sse-framing-crosscheck.mjs`.
//!
//! Inputs are fixed literals mirrored by the JS side; this is a behaviour
//! comparison, not a table copy.

use formats_core::{CLAUDE, OLLAMA, OPENAI, OPENAI_RESPONSES};
use serde_json::{json, Map, Value};
use sse_framing_core::stream_lines::*;
use sse_framing_core::*;

fn main() {
    let mut out = Map::new();
    const NOW: i64 = 1_700_000_000_000;

    // --- formatSSE ----------------------------------------------------------
    let cases: Vec<(Option<Value>, &str)> = vec![
        (None, OPENAI),
        (None, OPENAI),
        (Some(json!({"done": true})), OPENAI),
        (Some(json!({"done": false, "a": 1})), OPENAI),
        (Some(json!({"done": 0, "a": 1})), OPENAI),
        (Some(json!({"done": "", "a": 1})), OPENAI),
        (Some(json!({"id": "c", "choices": []})), OPENAI),
        (Some(json!("hello")), OPENAI),
        (Some(json!(5)), OPENAI),
        (Some(json!([1, "two", null])), OPENAI),
        (Some(json!({})), OPENAI),
        (Some(json!(false)), OPENAI),
        (Some(json!(0)), OPENAI),
        (Some(json!("")), OPENAI),
        (
            Some(json!({"event": "e", "data": {"type": "t", "n": 1}})),
            OPENAI_RESPONSES,
        ),
        (Some(json!({"event": "e", "data": null})), OPENAI_RESPONSES),
        (Some(json!({"event": "e", "data": 0})), OPENAI_RESPONSES),
        (Some(json!({"event": "e", "data": ""})), OPENAI_RESPONSES),
        (
            Some(json!({"event": "", "data": {"a": 1}})),
            OPENAI_RESPONSES,
        ),
        (Some(json!({"event": "e", "data": "s"})), OPENAI_RESPONSES),
        (
            Some(json!({"event": "e", "data": {"usage": null, "id": "r"}})),
            OPENAI_RESPONSES,
        ),
        (Some(json!({"type": "content_block_delta", "x": 1})), CLAUDE),
        (Some(json!({"x": 1})), CLAUDE),
        (Some(json!({"type": "", "x": 1})), CLAUDE),
        (Some(json!({"type": "content_block_delta"})), OPENAI),
        (
            Some(json!({"response": {"usage": null, "id": "r"}, "z": 1})),
            OPENAI_RESPONSES,
        ),
        (
            Some(json!({"usage": {"perf_metrics": null, "tokens": 5}})),
            OPENAI,
        ),
        (
            Some(json!({"usage": {"perf_metrics": {"x": 1}, "tokens": 5}})),
            OPENAI,
        ),
        (
            Some(
                json!({"a": {"response": {"usage": null, "b": {"response": {"usage": null, "c": 1}}}}}),
            ),
            OPENAI,
        ),
        (Some(json!({"s": "héllo 😀 \"q\" \\ \n\t"})), OPENAI),
        (
            Some(json!({"i": 9007199254740991i64, "f": 0.1, "neg": -0.0, "e": 1e21})),
            OPENAI,
        ),
        (Some(json!({"z": 1, "a": 2, "m": {"y": 3, "b": 4}})), OPENAI),
    ];
    out.insert(
        "formatSse".into(),
        Value::Array(
            cases
                .iter()
                .map(|(data, format)| json!(format_sse(data.as_ref(), format)))
                .collect(),
        ),
    );

    // --- getOpenAIResponsesEventName ---------------------------------------
    let event_name_cases: Vec<(Option<&str>, Option<Value>)> = vec![
        (Some("x"), Some(json!({"type": "y"}))),
        (Some("response.done"), Some(json!({"type": "other"}))),
        (Some(""), Some(json!({"type": "response.done"}))),
        (None, Some(json!({"type": "response.done"}))),
        (None, Some(json!({"type": "response.done"}))),
        (Some("x"), None),
        (None, None),
        (None, Some(json!({"type": 5}))),
        (None, Some(json!({"a": 1}))),
        (None, Some(json!("str"))),
    ];
    out.insert(
        "eventName".into(),
        Value::Array(
            event_name_cases
                .iter()
                .map(|(name, chunk)| json!(get_openai_responses_event_name(*name, chunk.as_ref())))
                .collect(),
        ),
    );

    // --- isOpenAIResponsesTerminalEvent ------------------------------------
    let terminal_cases: Vec<(Option<&str>, Option<Value>)> = vec![
        (Some("response.completed"), None),
        (Some("response.done"), None),
        (Some("response.failed"), None),
        (Some("error"), None),
        (None, Some(json!({"type": "error"}))),
        (
            Some("response.created"),
            Some(json!({"response": {"status": "completed"}})),
        ),
        (
            Some("response.created"),
            Some(json!({"response": {"status": "failed"}})),
        ),
        (
            Some("response.created"),
            Some(json!({"response": {"status": "in_progress"}})),
        ),
        (
            Some("response.created"),
            Some(json!({"response": {"status": 200}})),
        ),
        (
            Some("response.created"),
            Some(json!({"type": "response.created"})),
        ),
        (None, None),
        (Some("response.output_text.delta"), None),
    ];
    out.insert(
        "terminal".into(),
        Value::Array(
            terminal_cases
                .iter()
                .map(|(name, chunk)| {
                    json!(is_openai_responses_terminal_event(*name, chunk.as_ref()))
                })
                .collect(),
        ),
    );

    out.insert(
        "incompleteFailure".into(),
        json!(format_incomplete_openai_responses_stream_failure(NOW)),
    );
    out.insert(
        "abortedTerminal".into(),
        json!(build_aborted_responses_terminal_text(NOW)),
    );

    // --- parseSSELine -------------------------------------------------------
    let line_cases: Vec<(Option<&str>, Option<&str>)> = vec![
        (Some(r#"{"a":1}"#), Some(OLLAMA)),
        (Some(r#"  {"a":1}  "#), Some(OLLAMA)),
        (Some("5"), Some(OLLAMA)),
        (Some("data: {\"a\":1}"), Some(OLLAMA)),
        (Some(r#"{"a":1}"#), None),
        (Some(r#"data: {"a":1}"#), None),
        (Some(r#"data:{"a":1}"#), None),
        (Some(r#"data:   {"a": 1}   "#), None),
        (Some("data: [DONE]"), None),
        (Some("data:  [DONE]  "), None),
        (Some(r#"event: message"#), None),
        (Some(""), None),
        (None, None),
        (Some("data: null"), None),
        (Some(r#"data: {"a":"#), None),
        (Some(r#"data: {"s":"\u00e9\ud83d\ude00"}"#), None),
        (Some(r#"data: [1,2]"#), None),
        (Some(r#"data: "str""#), None),
        (Some(r#"data: 5"#), None),
        (Some(r#"data: true"#), None),
        (Some("D: {\"a\":1}"), None),
        (Some(r#"x{"a":1}"#), Some(OLLAMA)),
    ];
    out.insert(
        "parseSseLine".into(),
        Value::Array(
            line_cases
                .iter()
                .map(|(line, format)| parse_sse_line(*line, *format).unwrap_or(Value::Null))
                .collect(),
        ),
    );

    // --- hasValuableContent ------------------------------------------------
    let valuable_cases: Vec<(Value, &str)> = vec![
        (json!({"choices": [{"delta": {"content": "x"}}]}), OPENAI),
        (json!({"choices": [{"delta": {"content": ""}}]}), OPENAI),
        (json!({"choices": [{"delta": {"content": null}}]}), OPENAI),
        (
            json!({"choices": [{"delta": {"reasoning_content": "r"}}]}),
            OPENAI,
        ),
        (
            json!({"choices": [{"delta": {"reasoning_content": ""}}]}),
            OPENAI,
        ),
        (
            json!({"choices": [{"delta": {"tool_calls": [{}]}}]}),
            OPENAI,
        ),
        (json!({"choices": [{"delta": {"tool_calls": []}}]}), OPENAI),
        (
            json!({"choices": [{"delta": {"tool_calls": null}}]}),
            OPENAI,
        ),
        (
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            OPENAI,
        ),
        (
            json!({"choices": [{"delta": {}, "finish_reason": ""}]}),
            OPENAI,
        ),
        (
            json!({"choices": [{"delta": {"role": "assistant"}}]}),
            OPENAI,
        ),
        (json!({"choices": [{"delta": {"role": ""}}]}), OPENAI),
        (json!({"choices": [{"delta": null}]}), OPENAI),
        (json!({"choices": []}), OPENAI),
        (json!({}), OPENAI),
        (json!({"choices": [{"delta": {"content": "x"}}]}), CLAUDE),
        (
            json!({"type": "content_block_delta", "delta": {"text": ""}}),
            CLAUDE,
        ),
        (
            json!({"type": "content_block_delta", "delta": {"text": "t"}}),
            CLAUDE,
        ),
        (
            json!({"type": "content_block_delta", "delta": {"thinking": "h"}}),
            CLAUDE,
        ),
        (
            json!({"type": "content_block_delta", "delta": {"partial_json": "{"}}),
            CLAUDE,
        ),
        (json!({"type": "content_block_delta"}), CLAUDE),
        (json!({"type": "message_start"}), CLAUDE),
        (json!({}), CLAUDE),
        (
            json!({"type": "content_block_delta", "delta": {"text": ""}}),
            OLLAMA,
        ),
    ];
    out.insert(
        "valuable".into(),
        Value::Array(
            valuable_cases
                .iter()
                .map(|(chunk, format)| json!(has_valuable_content(chunk, format)))
                .collect(),
        ),
    );

    // --- ensureStreamToolCallIds -------------------------------------------
    // One scripted sequence: id on the first fragment, a repeat of index 0 with
    // no id, a brand-new index with no id, then that same new index again.
    let script: Vec<Value> = vec![
        json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_a", "function": {"name": "f"}}]}}]}),
        json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{}"}}]}}]}),
        json!({"choices": [{"delta": {"tool_calls": [{"index": 2}]}}]}),
        json!({"choices": [{"delta": {"tool_calls": [{"index": 2, "function": {"arguments": "1"}}]}}]}),
        json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": ""}]}}]}),
        json!({"choices": [{"delta": {}}]}),
        json!({}),
        json!({"choices": [{"delta": {"tool_calls": "notarray"}}]}),
    ];
    let mut seen = StreamToolCallIds::new();
    let mut changed: Vec<bool> = Vec::new();
    let mut after: Vec<Value> = Vec::new();
    for mut chunk in script {
        changed.push(ensure_stream_tool_call_ids(&mut chunk, &mut seen, NOW));
        after.push(chunk);
    }
    out.insert(
        "toolCallChanged".into(),
        Value::Array(changed.into_iter().map(Value::Bool).collect()),
    );
    out.insert("toolCallChunks".into(), Value::Array(after));
    out.insert(
        "toolCallSeen".into(),
        Value::Array(
            [json!(0), json!(2), json!(3)]
                .iter()
                .map(|i| json!(seen.get(i).map(str::to_string)))
                .collect(),
        ),
    );

    // --- fixInvalidId -------------------------------------------------------
    let invalid_cases: Vec<Value> = vec![
        json!({"id": "chat"}),
        json!({"id": "completion"}),
        json!({"id": "short"}),
        json!({"id": "chatcmpl-abcdefgh"}),
        json!({"id": "12345678"}),
        json!({"id": "1234567"}),
        json!({"id": ""}),
        json!({"id": 5}),
        json!({}),
        json!({"id": "chat", "extend_fields": {"requestId": "r1"}}),
        json!({"id": "chat", "extend_fields": {"traceId": "t1"}}),
        json!({"id": "chat", "extend_fields": {"requestId": "", "traceId": "t1"}}),
        json!({"id": "chat", "extend_fields": {"requestId": 0, "traceId": 7}}),
        json!({"id": "chat", "extend_fields": {}}),
        json!({"id": "chat", "extend_fields": null}),
        json!([1, 2]),
        json!("string"),
        json!(null),
        json!({"id": "😀😀😀😀", "extend_fields": {"traceId": "z"}}),
    ];
    let mut invalid_changed: Vec<bool> = Vec::new();
    let mut invalid_after: Vec<Value> = Vec::new();
    for case in invalid_cases {
        let mut parsed = case;
        invalid_changed.push(fix_invalid_id(&mut parsed, NOW));
        invalid_after.push(parsed);
    }
    out.insert(
        "fixIdChanged".into(),
        Value::Array(invalid_changed.into_iter().map(Value::Bool).collect()),
    );
    out.insert("fixIdAfter".into(), Value::Array(invalid_after));

    // --- fallbackToolCallId -------------------------------------------------
    let fallback_cases: Vec<Option<Value>> = vec![
        None,
        Some(json!(null)),
        Some(json!(0)),
        Some(json!(2)),
        Some(json!("x")),
        Some(json!(1.5)),
        Some(json!(true)),
        Some(json!(false)),
        Some(json!([1, 2])),
    ];
    out.insert(
        "fallbackIds".into(),
        Value::Array(
            fallback_cases
                .iter()
                .map(|i| json!(tool_call_core::fallback_tool_call_id(i.as_ref(), NOW)))
                .collect(),
        ),
    );

    // --- buildStreamErrorBytes ---------------------------------------------
    let error_cases: Vec<(u16, Option<&str>, &str)> = vec![
        (504, Some("upstream timed out"), CLAUDE),
        (504, Some("upstream timed out"), OPENAI),
        (500, None, OPENAI),
        (502, None, CLAUDE),
        (429, Some(""), OPENAI),
        (418, Some("teapot"), OPENAI),
        (400, Some("bad"), OLLAMA),
    ];
    out.insert(
        "streamErrors".into(),
        Value::Array(
            error_cases
                .iter()
                .map(|(status, msg, format)| json!(build_stream_error_text(*status, *msg, format)))
                .collect(),
        ),
    );

    println!(
        "{}",
        serde_json::to_string(&Value::Object(out)).expect("serialise")
    );
}
