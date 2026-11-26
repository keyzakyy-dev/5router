//! Emits `transformEventStreamToSSE` results for
//! `tests/compat/kiro-executor-transform-crosscheck.mjs`.
//!
//! Each case is a list of scripted upstream byte chunks. The example feeds them
//! the way the executor's reader loop does — one `push_bytes` per chunk, an idle
//! comment per chunk that validated a frame but emitted no delta — then calls
//! `finish`.

use kiro_executor_core::transform::{TransformOptions, TransformState};
use serde_json::{json, Value};

const CREATED: i64 = 1_700_000_000;
const RESPONSE_ID: &str = "chatcmpl-1700000000000";
const MODEL: &str = "claude-sonnet-4.5";
const CONTEXT_WINDOW: i64 = 200_000;

/// `base64.b64decode` on a case's chunk list.
fn chunks_from(base64_chunks: &[String]) -> Vec<Vec<u8>> {
    base64_chunks
        .iter()
        .map(|chunk| utils_core::base64_node::decode(chunk))
        .collect()
}

fn run(base64_chunks: &[String], max_tool_bytes: Option<u64>) -> Value {
    let mut options = TransformOptions::default();
    if let Some(max) = max_tool_bytes {
        options.max_tool_bytes = max;
    }
    let mut state = TransformState::with_options(
        RESPONSE_ID.to_string(),
        CREATED,
        MODEL.to_string(),
        CONTEXT_WINDOW,
        options,
    );

    let mut events: Vec<String> = Vec::new();
    let mut idle_comments: Vec<usize> = Vec::new();
    for chunk in chunks_from(base64_chunks).iter() {
        let mut out = Default::default();
        if !state.push_bytes(chunk, &mut out) {
            events.extend(out.events);
            idle_comments.push(usize::MAX);
            break;
        }
        events.extend(out.events);
        if out.idle_comment {
            // The JS writes this into the same stream, before the next read.
            events.push(kiro_executor_core::transform::IDLE_COMMENT.to_string());
        }
        if out.finished {
            idle_comments.push(usize::MAX);
            break;
        }
    }
    if !state.is_finished() {
        let mut out = Default::default();
        state.finish(&mut out);
        events.extend(out.events);
    }

    json!({
        "events": events,
        "idleComments": idle_comments.into_iter().filter(|i| *i != usize::MAX).collect::<Vec<_>>(),
        "terminal": state.last_terminal_state(),
        "usage": state.usage(),
        "droppedTools": state.dropped_tools(),
    })
}

/// Build one EventStream: `(:message-type`, `:event-type`, `:content-type`) with
/// a JSON payload.
fn events_to_chunk(events: &[(String, Value)]) -> String {
    // Encoded by the JS side; here we only need the shape for reference.
    let _ = events;
    String::new()
}

fn main() {
    let raw = std::fs::read_to_string("crates/kiro-executor-core/examples/cases.json")
        .expect("cases.json next to this example");
    let cases: Vec<Value> = serde_json::from_str(&raw).expect("valid JSON");
    let _ = events_to_chunk;

    let results: Vec<Value> = cases
        .iter()
        .map(|case| {
            let chunks: Vec<String> = case["chunks"]
                .as_array()
                .expect("chunks")
                .iter()
                .map(|c| c.as_str().expect("base64 string").to_string())
                .collect();
            let max_tool_bytes = case.get("maxToolBytes").and_then(Value::as_u64);
            run(&chunks, max_tool_bytes)
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "transform": results })).expect("json")
    );
}
