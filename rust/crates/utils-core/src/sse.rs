//! Port of `open-sse/utils/sse.js` and `open-sse/utils/sseConstants.js`.
//!
//! Key order is meaningful: `sseChunk` serialises the caller's object and
//! `chatChunkSse` writes a fixed field order (id, object, created, model,
//! choices). `serde_json`'s `preserve_order` keeps it (R1).

use serde_json::{json, Map, Value};

pub const SSE_DONE: &str = "data: [DONE]\n\n";

/// `SSE_HEADERS` — (name, value) in insertion order.
pub const SSE_HEADERS: [(&str, &str); 3] = [
    ("Content-Type", "text/event-stream"),
    ("Cache-Control", "no-cache"),
    ("Connection", "keep-alive"),
];

/// `SSE_HEADERS_NO_BUFFER` — for web-cookie executors behind nginx.
pub const SSE_HEADERS_NO_BUFFER: [(&str, &str); 3] = [
    ("Content-Type", "text/event-stream"),
    ("Cache-Control", "no-cache"),
    ("X-Accel-Buffering", "no"),
];

/// `SSE_HEADERS_CORS` — client-facing SSE with permissive CORS.
pub const SSE_HEADERS_CORS: [(&str, &str); 4] = [
    ("Content-Type", "text/event-stream"),
    ("Cache-Control", "no-cache"),
    ("Connection", "keep-alive"),
    ("Access-Control-Allow-Origin", "*"),
];

/// `sseChunk(data)` — `data: <JSON>\n\n`.
pub fn sse_chunk(data: &Value) -> String {
    format!(
        "data: {}\n\n",
        serde_json::to_string(data).expect("serialise")
    )
}

pub struct ChatChunk {
    pub id: String,
    pub created: i64,
    pub model: String,
    pub delta: Map<String, Value>,
    pub finish_reason: Option<String>,
}

/// `chatChunkSse` — field order id, object, created, model, choices; the inner
/// choice is index, delta, finish_reason and `finish_reason` is `null` by default.
pub fn chat_chunk_sse(c: ChatChunk) -> String {
    let mut frame = Map::new();
    frame.insert("id".into(), Value::String(c.id));
    frame.insert(
        "object".into(),
        Value::String("chat.completion.chunk".into()),
    );
    frame.insert("created".into(), json!(c.created));
    frame.insert("model".into(), Value::String(c.model));
    let mut choice = Map::new();
    choice.insert("index".into(), json!(0));
    choice.insert("delta".into(), Value::Object(c.delta));
    choice.insert(
        "finish_reason".into(),
        match c.finish_reason {
            Some(s) => Value::String(s),
            None => Value::Null,
        },
    );
    frame.insert("choices".into(), Value::Array(vec![Value::Object(choice)]));
    sse_chunk(&Value::Object(frame))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_format_and_key_order() {
        let d: Value = serde_json::from_str(r#"{"a":1,"b":[1,2]}"#).unwrap();
        assert_eq!(sse_chunk(&d), "data: {\"a\":1,\"b\":[1,2]}\n\n");
    }

    #[test]
    fn chat_chunk_matches_js() {
        let mut delta = Map::new();
        delta.insert("content".into(), json!("x"));
        let got = chat_chunk_sse(ChatChunk {
            id: "i".into(),
            created: 1,
            model: "m".into(),
            delta,
            finish_reason: None,
        });
        assert_eq!(
            got,
            "data: {\"id\":\"i\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"x\"},\"finish_reason\":null}]}\n\n"
        );
    }

    #[test]
    fn constants_match_js() {
        assert_eq!(SSE_DONE, "data: [DONE]\n\n");
        assert_eq!(SSE_HEADERS[2], ("Connection", "keep-alive"));
        assert_eq!(SSE_HEADERS_NO_BUFFER[2], ("X-Accel-Buffering", "no"));
        assert_eq!(SSE_HEADERS_CORS[3], ("Access-Control-Allow-Origin", "*"));
    }
}
