//! Port of `open-sse/utils/ollamaTransform.js` as a state machine (ADR-010 D-5).
//!
//! The JS wraps a `TransformStream`; here the same state (`buffer`,
//! `pendingToolCalls`) lives in the struct and `push`/`flush` return the bytes
//! the JS would have enqueued. The stream adapter itself is Fase 5 work.
//!
//! Two behaviours are preserved on purpose, because a client sees them:
//! * `finish_reason: "stop"` with no pending tool calls emits `done:true`, and
//!   `flush()` then emits `done:true` again — every stream ends with two done
//!   lines.
//! * `parseInt`-style JSON parse failures are swallowed silently.

use serde_json::{json, Value};
use std::collections::BTreeMap;

struct PendingToolCall {
    /// Captured by the JS but never emitted in the Ollama payload; kept so the
    /// struct mirrors the source and Fase 5 can use it if the format changes.
    #[allow(dead_code)]
    id: Option<Value>,
    name: String,
    arguments: String,
}

pub struct OllamaTransformer {
    model: String,
    buffer: String,
    /// Keyed by `tc.index`; JS `Object.values` iterates integer keys ascending,
    /// which `BTreeMap` reproduces.
    pending: BTreeMap<i64, PendingToolCall>,
}

impl OllamaTransformer {
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            buffer: String::new(),
            pending: BTreeMap::new(),
        }
    }

    /// Feed one decoded chunk. Returns the NDJSON bytes to enqueue.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.buffer.push_str(&String::from_utf8_lossy(chunk));
        let mut out = String::new();

        // Split on '\n', keeping the unterminated tail in the buffer.
        while let Some(nl) = self.buffer.find('\n') {
            let line: String = self.buffer.drain(..=nl).collect();
            let line = line.trim_end_matches('\n');
            self.process_line(line, &mut out);
        }
        out.into_bytes()
    }

    /// End of stream: JS `flush` always emits one final `done:true`.
    pub fn flush(&mut self) -> Vec<u8> {
        self.end_line()
    }

    fn end_line(&self) -> Vec<u8> {
        format!(
            "{}\n",
            json!({
                "model": self.model,
                "message": {"role": "assistant", "content": ""},
                "done": true,
            })
        )
        .into_bytes()
    }

    fn process_line(&mut self, line: &str, out: &mut String) {
        if !line.starts_with("data:") {
            return;
        }
        let data = line[5..].trim();
        if data == "[DONE]" {
            out.push_str(&String::from_utf8_lossy(&self.end_line()));
            return;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(data) else {
            return;
        };
        let choice = parsed.get("choices").and_then(|c| c.get(0));
        let empty = serde_json::Map::new();
        let delta = choice
            .and_then(|c| c.get("delta"))
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let content = delta.get("content").and_then(Value::as_str).unwrap_or("");

        if let Some(Value::Array(tool_calls)) = delta.get("tool_calls") {
            for tc in tool_calls {
                let idx = tc.get("index").and_then(Value::as_i64).unwrap_or(0);
                let entry = self.pending.entry(idx).or_insert_with(|| PendingToolCall {
                    id: tc.get("id").cloned(),
                    name: String::new(),
                    arguments: String::new(),
                });
                if let Some(name) = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                {
                    entry.name.push_str(name);
                }
                if let Some(args) = tc
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                {
                    entry.arguments.push_str(args);
                }
            }
        }

        if !content.is_empty() {
            out.push_str(&format!(
                "{}\n",
                json!({
                    "model": self.model,
                    "message": {"role": "assistant", "content": content},
                    "done": false,
                })
            ));
        }

        let finish = choice
            .and_then(|c| c.get("finish_reason"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if finish == "tool_calls" || finish == "stop" {
            if self.pending.is_empty() {
                if finish == "stop" {
                    out.push_str(&String::from_utf8_lossy(&self.end_line()));
                }
            } else {
                let calls: Vec<Value> = self
                    .pending
                    .values()
                    .map(|tc| {
                        // `JSON.parse(arguments || "{}")`, falling back to {} on error.
                        let parsed_args: Value = serde_json::from_str(if tc.arguments.is_empty() {
                            "{}"
                        } else {
                            &tc.arguments
                        })
                        .unwrap_or_else(|_| json!({}));
                        json!({
                            "function": {"name": tc.name, "arguments": parsed_args},
                        })
                    })
                    .collect();
                out.push_str(&format!(
                    "{}\n",
                    json!({
                        "model": self.model,
                        "message": {"role": "assistant", "content": "", "tool_calls": calls},
                        "done": true,
                    })
                ));
                self.pending.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&str]) -> String {
        let mut t = OllamaTransformer::new("m");
        let mut out = Vec::new();
        for c in chunks {
            out.extend(t.push(c.as_bytes()));
        }
        out.extend(t.flush());
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn content_then_stop_emits_two_done_lines() {
        let got = run(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"b\"},\"finish_reason\":\"stop\"}]}\n\n",
        ]);
        let lines: Vec<&str> = got.lines().collect();
        assert_eq!(
            lines,
            vec![
                r#"{"model":"m","message":{"role":"assistant","content":"b"},"done":false}"#,
                r#"{"model":"m","message":{"role":"assistant","content":""},"done":true}"#,
                r#"{"model":"m","message":{"role":"assistant","content":""},"done":true}"#,
            ]
        );
    }

    #[test]
    fn tool_calls_are_accumulated_and_parsed() {
        let got = run(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"t1\",\"function\":{\"name\":\"f\",\"arguments\":\"{\\\"a\\\"\"}}]}}]}\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\":1}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n",
        ]);
        let lines: Vec<&str> = got.lines().collect();
        assert_eq!(
            lines[1],
            r#"{"model":"m","message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":"f","arguments":{"a":1}}}]},"done":true}"#
        );
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn partial_chunk_stays_buffered_until_newline() {
        let mut t = OllamaTransformer::new("m");
        // The trailing line has no newline yet, so nothing is emitted for it.
        let first = t.push(b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n");
        assert_eq!(
            String::from_utf8(first).unwrap(),
            "{\"model\":\"m\",\"message\":{\"role\":\"assistant\",\"content\":\"a\"},\"done\":false}\n"
        );
        let second = t.push(b"data: [DONE]");
        assert!(second.is_empty(), "unterminated line must stay buffered");
        let third = t.push(b"\n");
        assert_eq!(third.len(), "{\"model\":\"m\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n".len());
    }

    #[test]
    fn malformed_json_is_ignored() {
        let got = run(&["data: notjson\n"]);
        assert_eq!(
            got,
            "{\"model\":\"m\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n"
        );
    }

    #[test]
    fn done_marker_emits_end_and_flush_adds_another() {
        let got =
            run(&["data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\ndata: [DONE]\n\n"]);
        assert_eq!(
            got.lines().filter(|l| l.contains("\"done\":true")).count(),
            2
        );
    }

    #[test]
    fn tools_without_finish_reason_are_dropped_but_done_lines_remain() {
        let got = run(&[
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"i\",\"function\":{\"name\":\"f\",\"arguments\":\"\"}}]}}]}\n\ndata: [DONE]\n\n",
        ]);
        let lines: Vec<&str> = got.lines().collect();
        // Pending tool calls are never emitted without a finish_reason (JS does
        // the same), but [DONE] and flush each emit a done line.
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| !l.contains("tool_calls")));
    }
}
