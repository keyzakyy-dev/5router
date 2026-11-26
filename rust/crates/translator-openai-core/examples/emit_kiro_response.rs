//! Emits `kiroToOpenAIResponse` results for
//! `tests/compat/translator-kiro-response-crosscheck.mjs`.

use serde_json::{json, Map, Value};
use translator_openai_core::kiro_response::{kiro_to_openai_response, KiroResponseState};

const NOW: i64 = 1_700_000_000_000;

fn run(chunks: &[Value], tool_name_map: Option<Vec<(String, String)>>) -> Value {
    let mut state = KiroResponseState::new();
    state.tool_name_map = tool_name_map;
    let steps: Vec<Value> = chunks
        .iter()
        .map(|chunk| {
            kiro_to_openai_response(
                if chunk.is_null() { None } else { Some(chunk) },
                &mut state,
                NOW,
            )
            .unwrap_or(Value::Null)
        })
        .collect();
    // `chunkIndex` is only initialised by the non-passthrough path, so it stays
    // absent (JS `undefined`) until an event chunk arrives.
    let mut out = Map::new();
    out.insert("steps".into(), Value::Array(steps));
    out.insert(
        "finishReason".into(),
        state.finish_reason.clone().unwrap_or(Value::Null),
    );
    out.insert("usage".into(), state.usage.clone().unwrap_or(Value::Null));
    if state.chunk_index_initialised {
        out.insert("chunkIndex".into(), json!(state.chunk_index));
    }
    out.insert("hadToolUse".into(), json!(state.had_tool_use));
    Value::Object(out)
}

fn main() {
    // Every event type, in order, with the first chunk carrying `role`.
    let events: Vec<Value> = vec![
        json!({"_eventType": "assistantResponseEvent", "content": "He"}),
        json!({"assistantResponseEvent": {"content": "llo"}}),
        json!({"_eventType": "reasoningContentEvent", "text": "thinking"}),
        json!({"reasoningContentEvent": "raw reasoning"}),
        json!({"_eventType": "usageEvent", "inputTokens": 3, "outputTokens": 2}),
        json!({"_eventType": "toolUseEvent", "toolUseId": "t1", "name": "read_ide", "input": {"p": 1}}),
        json!({"_eventType": "assistantResponseEvent", "content": "after"}),
        json!({"_eventType": "messageStopEvent"}),
        // Unknown events are skipped.
        json!({"_eventType": "supplementaryWebLinksEvent"}),
        json!({"_eventType": "done"}),
        json!({"_eventType": "assistantResponseEvent"}),
        json!({"event": "assistantResponseEvent", "content": "via event key"}),
        Value::Null,
    ];

    // SSE strings: `event:`/`data:`, `:event-type:`, a bare JSON line, a
    // non-JSON line, and a body with no data at all.
    let strings: Vec<Value> = vec![
        json!("event: assistantResponseEvent\ndata: {\"content\":\"from sse\"}"),
        json!(":event-type: reasoningContentEvent\n:content-type: application/json\ndata: {\"text\":\"r\"}"),
        json!("{\"_eventType\":\"assistantResponseEvent\",\"content\":\"bare json\"}"),
        json!("data: not json at all"),
        json!("event: usageEvent\n:content-type: application/json"),
        json!("{\"choices\":[{\"delta\":{\"content\":\"x\"}}]}"),
    ];

    // A passthrough OpenAI chunk, with and without cloaked names.
    let passthrough: Vec<Value> = vec![
        json!({"object": "chat.completion.chunk", "id": "c1", "choices": [
            {"index": 0, "delta": {"tool_calls": [
                {"index": 0, "id": "t1", "function": {"name": "read_ide", "arguments": "{}"}},
                {"index": 1, "function": {"arguments": "{}"}},
            ]}},
            {"index": 1, "delta": {"content": "no calls"}},
            {"index": 2},
        ]}),
        json!({"object": "chat.completion", "choices": [{"index": 0}]}),
        json!({"object": "chat.completion.chunk"}),
    ];

    let out = json!({
        "events": run(&events, Some(vec![("read_ide".to_string(), "read".to_string())])),
        "strings": run(&strings, None),
        "passthroughWithMap": run(
            &passthrough,
            Some(vec![("read_ide".to_string(), "read".to_string())]),
        ),
        "passthroughWithoutMap": run(&passthrough, None),
        "emptyMapIsPassthrough": run(
            &[json!({"object": "chat.completion.chunk", "id": "c", "choices": []})],
            Some(Vec::new()),
        ),
    });
    println!("{}", serde_json::to_string(&out).expect("serialisable"));
}
