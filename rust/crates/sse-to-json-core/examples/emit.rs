//! Emits the forced-SSE-to-JSON results for
//! `tests/compat/sse-to-json-crosscheck.mjs`.
//!
//! Every case runs with a fixed clock so ids and `created_at` are comparable.

use serde_json::{json, Value};
use sse_to_json_core::stream_to_json::convert_responses_stream_to_json;
use sse_to_json_core::{forced_sse_to_json, parse_sse_to_openai_response, ForcedSseOutcome};

const NOW: i64 = 1_700_000_000_000;

fn responses_sse() -> String {
    [
        ("response.created", json!({"type": "response.created", "response": {"id": "resp_abc", "created_at": 1234}})),
        ("response.output_item.done", json!({"type": "response.output_item.done", "output_index": 0,
            "item": {"type": "reasoning", "summary": [{"type": "summary_text", "text": "think"}]}})),
        ("response.output_item.done", json!({"type": "response.output_item.done", "output_index": 1,
            "item": {"type": "message", "role": "assistant",
                     "content": [{"type": "output_text", "text": "hello"}]}})),
        ("response.output_item.done", json!({"type": "response.output_item.done", "output_index": 2,
            "item": {"type": "function_call", "call_id": "call_7", "name": "read", "arguments": "{\"p\":1}"}})),
        ("response.completed", json!({"type": "response.completed", "response": {
            "usage": {"input_tokens": 11, "output_tokens": 4, "total_tokens": 15,
                      "cache_read_input_tokens": 5}}})),
    ]
    .iter()
    .map(|(e, d)| format!("event: {e}\ndata: {}\n\n", serde_json::to_string(d).unwrap()))
    .collect()
}

fn chat_sse() -> &'static str {
    concat!(
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":77,\"model\":\"m\",",
        "\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"He\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"llo\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"hm\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[",
        "{\"index\":0,\"id\":\"call_a\",\"type\":\"function\",\"function\":{\"name\":\"re\",\"arguments\":\"{\\\"a\\\"\"}}]},",
        "\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[",
        "{\"index\":0,\"function\":{\"name\":\"ad\",\"arguments\":\":1}\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"id\":\"c1\",\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":3}}\n\n",
        "data: [DONE]\n\n",
    )
}

fn error_sse(status: Value) -> String {
    format!(
        "data: {}\n\n",
        serde_json::to_string(&json!({"error": {"message": "boom", "status": status}})).unwrap()
    )
}

fn outcome(out: ForcedSseOutcome) -> Value {
    match out {
        ForcedSseOutcome::Body(v) => json!({"kind": "body", "body": v}),
        ForcedSseOutcome::Error { status, message } => {
            json!({"kind": "error", "status": status, "message": message})
        }
        ForcedSseOutcome::NotSse => json!({"kind": "not-sse"}),
    }
}

/// `parseSSEToOpenAIResponse` in the source's own output shape: the body, the
/// `{ error }` wrapper, or `null`.
fn parsed(raw: &str, model: &str) -> Value {
    match parse_sse_to_openai_response(raw, model, NOW) {
        Ok(Some(v)) => v,
        Ok(None) => Value::Null,
        Err(e) => json!({ "error": e }),
    }
}

/// A cloaked-tool map: what the Claude OAuth path stores on the request body.
const NO_MAP: opencode_fingerprint_core::RenameMap = Vec::new();

fn cloaked_map() -> opencode_fingerprint_core::RenameMap {
    vec![
        ("Read_ide".to_string(), "Read".to_string()),
        ("read_ide".to_string(), "read".to_string()),
    ]
}

/// A Responses stream whose function_call carries a cloaked name.
fn cloaked_responses_sse() -> String {
    [
        json!({"type": "response.created", "response": {"id": "resp_cl", "created_at": 9}}),
        json!({"type": "response.output_item.done", "output_index": 0,
               "item": {"type": "message", "role": "assistant",
                        "content": [{"type": "output_text", "text": "ok"}]}}),
        json!({"type": "response.output_item.done", "output_index": 1,
               "item": {"type": "function_call", "call_id": "call_c",
                        "name": "Read_ide", "arguments": "{}"}}),
        json!({"type": "response.completed", "response": {
            "usage": {"input_tokens": 2, "output_tokens": 1, "total_tokens": 3}}}),
    ]
    .iter()
    .map(|d| format!("event: {}\ndata: {d}\n\n", d["type"].as_str().unwrap()))
    .collect()
}

/// A Chat Completions stream whose tool_call carries a cloaked name.
fn cloaked_chat_sse() -> String {
    [
        json!({"id": "c", "choices": [{"index": 0, "finish_reason": null,
               "delta": {"content": "ok"}}]}),
        json!({"id": "c", "choices": [{"index": 0, "finish_reason": "tool_calls",
               "delta": {"tool_calls": [{"index": 0, "id": "call_x", "type": "function",
                          "function": {"name": "read_ide", "arguments": "{}"}}]}}]}),
    ]
    .iter()
    .map(|d| format!("data: {d}\n\n"))
    .collect()
}

fn main() {
    let rs = responses_sse();
    let out = json!({
        "convertResponses": convert_responses_stream_to_json(&rs, NOW),
        "convertResponsesEmpty": convert_responses_stream_to_json("", NOW),
        "parseChat": parsed(chat_sse(), "fallback-m"),
        "parseEmpty": parsed("", "fallback-m"),
        "parseError": parsed(&error_sse(json!(403)), "fallback-m"),
        "parseErrorNoStatus": parsed(&error_sse(json!(null)), "fallback-m"),
        // forced SSE → Responses client
        "forcedResponsesClient": outcome(forced_sse_to_json(
            &rs, "text/event-stream", "mock", "openai-responses", "openai-responses", "m", &[], &NO_MAP, NOW)),
        // Responses upstream, OpenAI client
        "forcedOpenaiClient": outcome(forced_sse_to_json(
            &rs, "text/event-stream", "mock", "openai", "openai-responses", "m", &[], &NO_MAP, NOW)),
        // Responses upstream, Gemini client
        "forcedGeminiClient": outcome(forced_sse_to_json(
            &rs, "text/event-stream", "mock", "gemini", "openai-responses", "m", &[], &NO_MAP, NOW)),
        // Chat upstream, Responses client
        "forcedChatToResponses": outcome(forced_sse_to_json(
            chat_sse(), "text/event-stream", "mock", "openai-responses", "openai", "m", &[], &NO_MAP, NOW)),
        // Chat upstream, OpenAI client
        "forcedChatToOpenai": outcome(forced_sse_to_json(
            chat_sse(), "text/event-stream", "mock", "openai", "openai", "m", &[], &NO_MAP, NOW)),
        // Chat upstream error chunk
        "forcedChatError": outcome(forced_sse_to_json(
            &error_sse(json!(403)), "text/event-stream", "mock", "openai", "openai", "m", &[], &NO_MAP, NOW)),
        // Not SSE at all
        "notSse": outcome(forced_sse_to_json(
            "{}", "application/json", "mock", "openai-responses", "openai", "m", &[], &NO_MAP, NOW)),
        // Cloaked tool names: Responses passthrough, Responses→Chat, and the
        // Chat-upstream branch. The last two go through different converters.
        "restoreResponses": outcome(forced_sse_to_json(
            &cloaked_responses_sse(), "text/event-stream", "mock",
            "openai-responses", "openai-responses", "m", &[], &cloaked_map(), NOW)),
        "restoreChatClient": outcome(forced_sse_to_json(
            &cloaked_responses_sse(), "text/event-stream", "mock",
            "openai", "openai-responses", "m", &[], &cloaked_map(), NOW)),
        "restoreChatBranch": outcome(forced_sse_to_json(
            &cloaked_chat_sse(), "text/event-stream", "mock",
            "openai-responses", "openai", "m", &[], &cloaked_map(), NOW)),
        // An empty map must leave the body byte-identical.
        "restoreNoMap": outcome(forced_sse_to_json(
            &cloaked_responses_sse(), "text/event-stream", "mock",
            "openai-responses", "openai-responses", "m", &[], &NO_MAP, NOW)),
    });
    println!("{}", serde_json::to_string(&out).expect("serialisable"));
}
