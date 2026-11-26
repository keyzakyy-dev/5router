//! Emits `translator-openai-core` results for
//! `tests/compat/translator-ollama-crosscheck.mjs` and
//! `tests/compat/translator-commandcode-crosscheck.mjs`.
//!
//! Inputs are fixed literals mirrored by the JS side. The clock is the same
//! constant on both sides (`Date.now` is stubbed there), because ids and
//! `created` are derived from it.

use serde_json::{json, Map, Value};
use translator_openai_core::claude::*;
use translator_openai_core::commandcode::*;
use translator_openai_core::gemini::*;
use translator_openai_core::ollama::*;
use translator_openai_core::openai_responses::*;
use utils_core::MemorySignatures;

const NOW: i64 = 1_700_000_000_000;

fn main() {
    let mut out = Map::new();

    // --- openaiToOllamaRequest ---------------------------------------------
    let request_cases: Vec<(Value, Value, Option<Value>)> = vec![
        (
            json!("m"),
            json!({
                "messages": [
                    {"role": "assistant", "tool_calls": [{"id": "c1", "function": {"name": "f", "arguments": "{\"a\":1}"}}]},
                    {"role": "tool", "tool_call_id": "c1", "content": "r"},
                    {"role": "user", "content": [
                        {"type": "text", "text": "a"},
                        {"type": "text", "text": "b"},
                        {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
                    ]},
                    {"role": "assistant", "content": "hi"},
                    {"role": "user", "content": ""},
                ],
                "temperature": 0.5,
                "max_tokens": 10,
                "top_p": 0.9,
                "tools": [{"x": 1}],
                "tool_choice": "auto",
            }),
            Some(json!(true)),
        ),
        (json!("m"), json!({"messages": []}), None),
        (
            json!("m"),
            json!({"messages": "notarray", "temperature": null, "tools": [], "tool_choice": ""}),
            Some(json!(false)),
        ),
        (
            json!("m"),
            json!({"messages": [
                {"role": "user", "content": "plain"},
                {"role": "tool", "content": "unmatched"},
                {"role": "tool", "tool_call_id": "zz", "content": "named", "name": "n1"},
                {"role": "tool", "tool_call_id": "zz", "content": ""},
                {"role": "assistant"},
            ]}),
            Some(json!(true)),
        ),
        (
            json!("m"),
            json!({"messages": [
                {"role": "assistant", "content": "c", "tool_calls": [
                    {"index": 2, "function": {"name": "g", "arguments": "notjson"}},
                    {"function": {"name": "h"}},
                    {"function": {"arguments": {"k": [1, 2]}}},
                ]},
            ]}),
            Some(json!(true)),
        ),
        (
            json!("m"),
            json!({"messages": [
                {"role": "user", "content": [
                    {"type": "image_url", "image_url": "data:image/jpeg;base64,QQ=="},
                    {"type": "image_url", "image_url": {"url": "https://x/y.png"}},
                    {"type": "image_url", "image_url": {}},
                    {"type": "image_url"},
                    {"type": "text", "text": ""},
                ]},
            ]}),
            Some(json!(true)),
        ),
        (
            json!("m"),
            json!({"messages": [{"role": "user", "content": [{"type": "text", "text": 5}]}]}),
            Some(json!(true)),
        ),
    ];
    out.insert(
        "request".into(),
        Value::Array(
            request_cases
                .iter()
                .map(|(model, body, stream)| openai_to_ollama_request(model, body, stream.as_ref()))
                .collect(),
        ),
    );

    // --- ollamaToOpenAIResponse (one scripted stream) -----------------------
    let stream_cases: Vec<Value> = vec![
        json!({"model": "om", "message": {"role": "assistant", "content": "He"}}),
        json!({"message": {"thinking": "hm"}}),
        json!({"message": {}}),
        json!({"message": {"content": "", "tool_calls": [
            {"function": {"index": 0, "name": "f", "arguments": "{\"a\":"}},
            {"id": "keep", "function": {"name": "g", "arguments": {"b": 2}}},
        ]}}),
        json!({"message": {"content": "llo"}}),
        json!({"done": true, "done_reason": "length", "prompt_eval_count": 3, "eval_count": 4}),
        json!("string"),
        json!(null),
    ];
    let mut state = OllamaResponseState {
        model: Some(json!("fallback")),
        ..OllamaResponseState::default()
    };
    let stream_out: Vec<Value> = stream_cases
        .iter()
        .map(|chunk| ollama_to_openai_response(chunk, &mut state, NOW).unwrap_or(Value::Null))
        .collect();
    out.insert("stream".into(), Value::Array(stream_out));
    out.insert(
        "streamState".into(),
        json!({
            "content": state.accumulated_content,
            "thinking": state.accumulated_thinking,
            "hadToolCalls": state.had_tool_calls,
        }),
    );

    // A tool-call stream whose final chunk has no `done_reason`.
    let mut tool_state = OllamaResponseState::default();
    let tool_out: Vec<Value> = [
        json!({"model": "tm", "message": {"tool_calls": [{"function": {"name": "f", "arguments": "{}"}}]}}),
        json!({"done": true}),
    ]
    .iter()
    .map(|chunk| ollama_to_openai_response(chunk, &mut tool_state, NOW).unwrap_or(Value::Null))
    .collect();
    out.insert("streamToolFinish".into(), Value::Array(tool_out));

    // A `done` chunk with no usage fields at all.
    let mut empty_state = OllamaResponseState::default();
    let empty_out =
        ollama_to_openai_response(&json!({"model": "em", "done": true}), &mut empty_state, NOW);
    out.insert("streamEmptyDone".into(), empty_out.unwrap_or(Value::Null));

    // --- ollamaBodyToOpenAI -------------------------------------------------
    let body_cases: Vec<Value> = vec![
        json!({"model": "om", "message": {"content": "hi", "tool_calls": [{"function": {"name": "f", "arguments": {"a": 1}}}]}, "done_reason": "stop", "prompt_eval_count": 3, "eval_count": 2}),
        json!({"message": {"content": "", "thinking": "t"}, "done_reason": "length"}),
        json!({"message": {}, "done_reason": "tool_calls"}),
        json!({"done_reason": "weird", "prompt_eval_count": 1, "eval_count": 1}),
        json!({"message": {"content": "x", "tool_calls": "notarray"}}),
    ];
    out.insert(
        "body".into(),
        Value::Array(
            body_cases
                .iter()
                .map(|b| ollama_body_to_openai(b, NOW))
                .collect(),
        ),
    );

    // --- commandCodeToOpenAIResponse (ADR-065) ------------------------------
    // One scripted stream. A `null` results entry is "no output"; an `{error}`
    // entry is the source's `throw`.
    let cc_events: Vec<Value> = vec![
        json!({"type": "start"}),
        json!({"type": "text-delta", "text": "He", "model": "cc"}),
        json!("data: {\"type\":\"text-delta\",\"delta\":\"llo\"}"),
        json!("{\"type\":\"reasoning-delta\",\"text\":\"think\"}"),
        json!({"type": "tool-input-start", "id": "t1", "toolName": "f"}),
        json!({"type": "tool-input-delta", "id": "t1", "delta": "{\"a\":"}),
        json!({"type": "tool-input-delta", "id": "nope", "delta": "x"}),
        json!({"type": "tool-call", "toolCallId": "t1", "toolName": "f", "input": "{}"}),
        json!({"type": "tool-call", "toolCallId": "t2", "toolName": "g", "input": {"b": 2}}),
        json!({"type": "finish-step", "finishReason": "tool-calls", "usage": {"inputTokens": 3, "outputTokens": 2}}),
        json!({"type": "finish"}),
        json!(""),
        json!("[DONE]"),
        json!("data: [DONE]"),
        json!("not json"),
        json!({"noType": true}),
        json!({"object": "chat.completion.chunk", "id": "passthrough"}),
        json!({"type": "text-delta", "text": ""}),
        json!({"type": "reasoning-delta", "text": ""}),
        json!({"type": "error", "error": "boom"}),
    ];
    let mut cc_state = CommandCodeState::default();
    let cc_out: Vec<Value> = cc_events
        .iter()
        .map(
            |event| match command_code_to_openai_response(event, &mut cc_state, NOW) {
                Ok(CommandCodeOutput::None) => Value::Null,
                Ok(CommandCodeOutput::Single(chunk)) => chunk,
                Ok(CommandCodeOutput::Many(chunks)) => Value::Array(chunks),
                Err(message) => json!({ "error": message }),
            },
        )
        .collect();
    out.insert("commandcodeEvents".into(), Value::Array(cc_events.clone()));
    out.insert("commandcode".into(), Value::Array(cc_out));

    // A fresh stream whose `finish` arrives with no prior `finish-step`.
    let mut plain_state = CommandCodeState::default();
    let plain: Vec<Value> = [
        json!({"type": "text-delta", "text": "x"}),
        json!({"type": "finish", "finishReason": "length", "totalUsage": {"inputTokens": 1, "outputTokens": 1}}),
    ]
    .iter()
    .map(|event| match command_code_to_openai_response(event, &mut plain_state, NOW) {
        Ok(CommandCodeOutput::None) => Value::Null,
        Ok(CommandCodeOutput::Single(chunk)) => chunk,
        Ok(CommandCodeOutput::Many(chunks)) => Value::Array(chunks),
        Err(message) => json!({ "error": message }),
    })
    .collect();
    out.insert("commandcodePlain".into(), Value::Array(plain));

    // --- Claude ↔ OpenAI (ADR-066) ------------------------------------------
    let claude_request_cases: Vec<(Value, Value, Option<Value>, bool)> = vec![
        (
            json!("m"),
            json!({
                "max_tokens": 100,
                "temperature": 0.2,
                "system": "plain system",
                "messages": [
                    {"role": "user", "content": "hi"},
                    {"role": "assistant", "content": [{"type": "text", "text": "a"}]},
                ],
                "tools": [{"name": "f", "description": "d", "input_schema": {"type": "object"}}],
                "tool_choice": {"type": "tool", "name": "f"},
                "reasoning_effort": "low",
            }),
            Some(json!(true)),
            false,
        ),
        (
            json!("m"),
            json!({
                "system": [
                    {"type": "text", "text": "x-anthropic-billing-header: a\nreal"},
                    {"type": "text", "text": "second", "cache_control": {"type": "ephemeral"}},
                    {"type": "text", "text": "x-anthropic-billing-header: b\n", "cache_control": {"k": 1}},
                ],
                "messages": [{"role": "user", "content": [{"type": "text", "text": "q"}]}],
                "tool_choice": "any",
            }),
            Some(json!(true)),
            true,
        ),
        (
            json!("m"),
            json!({
                "system": [{"type": "text", "text": "s"}],
                "messages": [],
            }),
            Some(json!(true)),
            false,
        ),
        (
            json!("m"),
            json!({
                "messages": [
                    {"role": "system", "content": [{"type": "text", "text": "mid"}]},
                    {"role": "system", "content": "  "},
                    {"role": "user", "content": [
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}},
                        {"type": "text", "text": "see"},
                    ]},
                    {"role": "assistant", "content": [
                        {"type": "tool_use", "id": "t1", "name": "f", "input": {"a": 1}},
                    ]},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
                    ]},
                ],
            }),
            None,
            false,
        ),
        (
            json!("m"),
            json!({
                "messages": [
                    {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "f", "input": {}}]},
                    {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": [
                        {"type": "text", "text": "a"},
                        {"type": "text", "text": "b"},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QQ=="}},
                    ]}]},
                ],
            }),
            Some(json!(true)),
            false,
        ),
        (
            json!("m"),
            json!({
                "max_tokens": 0,
                "messages": [{"role": "user", "content": []}],
                "output_config": {"effort": "high"},
                "reasoning": {"effort": "low"},
            }),
            Some(json!(false)),
            false,
        ),
    ];
    out.insert(
        "claudeRequest".into(),
        Value::Array(
            claude_request_cases
                .iter()
                .map(|(model, body, stream, preserve)| {
                    claude_to_openai_request(
                        model,
                        body,
                        stream.as_ref(),
                        ClaudeTranslateOptions {
                            preserve_cache_control: *preserve,
                        },
                    )
                })
                .collect(),
        ),
    );

    // --- claudeToOpenAIResponse (one scripted stream) ----------------------
    let claude_events: Vec<Value> = vec![
        json!({"type": "message_start", "message": {"id": "msg_1", "model": "claude-x",
            "usage": {"input_tokens": 4, "cache_read_input_tokens": 2, "cache_creation_input_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text"}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "He"}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "hm"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "t1", "name": "f"}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"a\":"}}),
        json!({"type": "content_block_start", "index": 2, "content_block": {"type": "server_tool_use"}}),
        json!({"type": "content_block_delta", "index": 2, "delta": {"type": "text_delta", "text": "skip"}}),
        json!({"type": "content_block_stop", "index": 2}),
        json!({"type": "message_delta", "usage": {"output_tokens": 5}, "delta": {"stop_reason": "tool_use"}}),
        json!({"type": "message_stop"}),
        json!({"type": "unknown"}),
    ];
    let mut claude_state = ClaudeResponseState::default();
    let claude_out: Vec<Value> = claude_events
        .iter()
        .map(|event| {
            claude_to_openai_response(event, &mut claude_state, NOW)
                .map(Value::Array)
                .unwrap_or(Value::Null)
        })
        .collect();
    out.insert("claudeEvents".into(), Value::Array(claude_out));

    // A refusal turn: no content blocks, an explanation, then `message_stop`
    // after the finish chunk already went out.
    let mut refusal_state = ClaudeResponseState::default();
    let refusal: Vec<Value> = [
        json!({"type": "message_start", "message": {"id": "msg_r", "model": "c"}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "refusal", "stop_details": {"explanation": "nope"}}}),
        json!({"type": "message_stop"}),
    ]
    .iter()
    .map(|event| {
        claude_to_openai_response(event, &mut refusal_state, NOW)
            .map(Value::Array)
            .unwrap_or(Value::Null)
    })
    .collect();
    out.insert("claudeRefusal".into(), Value::Array(refusal));

    // `message_stop` with no earlier `message_delta` and a pending tool call.
    let mut late_state = ClaudeResponseState::default();
    let late: Vec<Value> = [
        json!({"type": "message_start", "message": {"id": "msg_l", "model": "c", "usage": {"input_tokens": 2, "output_tokens": 1}}}),
    ]
    .iter()
    .map(|event| {
        claude_to_openai_response(event, &mut late_state, NOW)
            .map(Value::Array)
            .unwrap_or(Value::Null)
    })
    .collect();
    out.insert("claudeLateStart".into(), Value::Array(late));
    let late_stop =
        claude_to_openai_response(&json!({"type": "message_stop"}), &mut late_state, NOW);
    out.insert(
        "claudeLateStop".into(),
        late_stop.map(Value::Array).unwrap_or(Value::Null),
    );

    // --- openai-responses (ADR-067) ----------------------------------------
    let resp_chunks: Vec<Value> = vec![
        json!({"id": "c1", "object": "chat.completion.chunk",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": "He"}, "finish_reason": null}],
            "model": "om"}),
        json!({"id": "c1", "choices": [{"index": 0, "delta": {"content": "llo"}, "finish_reason": null}]}),
        json!({"id": "c1", "choices": [{"index": 0, "delta": {"content": "<think>hm</think>ans"}, "finish_reason": null}]}),
        json!({"id": "c1", "choices": [{"index": 0,
            "delta": {"tool_calls": [{"index": 0, "id": "t1", "function": {"name": "f", "arguments": "{\"a\":"}}]},
            "finish_reason": null}]}),
        json!({"id": "c1", "choices": [{"index": 0,
            "delta": {"tool_calls": [{"index": 0, "function": {"arguments": "1}"}}]},
            "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2}}),
        json!({"id": "c1", "choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 2}}),
        Value::Null,
    ];
    let mut resp_state = ResponsesState::for_responses(NOW);
    resp_state.target_format = Some("openai".to_string());
    let resp_out: Vec<Value> = resp_chunks
        .iter()
        .map(|chunk| {
            let events = openai_to_openai_responses_response(
                if chunk.is_null() { None } else { Some(chunk) },
                &mut resp_state,
            );
            Value::Array(
                events
                    .into_iter()
                    .map(|e| json!({ "event": e.event, "data": e.data }))
                    .collect(),
            )
        })
        .collect();
    out.insert("responsesForward".into(), Value::Array(resp_out));
    out.insert("responsesSeq".into(), json!(resp_state.seq));

    // Deferred completion on the direct route: `finish_reason` with no usage yet
    // must not emit `response.completed`.
    let mut defer_state = ResponsesState::for_responses(NOW);
    defer_state.target_format = Some("openai".to_string());
    let defer: Vec<Value> = [
        json!({"id": "c2", "choices": [{"index": 0, "delta": {"content": "x"}, "finish_reason": "stop"}]}),
    ]
    .iter()
    .chain(std::iter::once(&Value::Null))
    .map(|chunk| {
        let events = openai_to_openai_responses_response(
            if chunk.is_null() { None } else { Some(chunk) },
            &mut defer_state,
        );
        Value::Array(
            events
                .into_iter()
                .map(|e| json!({ "event": e.event, "data": e.data }))
                .collect(),
        )
    })
    .collect();
    out.insert("responsesDeferred".into(), Value::Array(defer));

    // --- the reverse direction ---------------------------------------------
    let reverse_events: Vec<Value> = vec![
        json!({"type": "response.output_text.delta", "delta": "He"}),
        json!({"type": "response.output_text.done", "text": "He"}),
        json!({"type": "response.output_item.added",
            "item": {"id": "i1", "type": "function_call", "call_id": "c9", "name": "f"}}),
        json!({"type": "response.function_call_arguments.delta", "item_id": "i1", "delta": "{\"a\":"}),
        json!({"type": "response.output_item.added",
            "item": {"id": "i2", "type": "custom_tool_call", "call_id": "c10", "name": "exec"}}),
        json!({"type": "response.custom_tool_call_input.delta", "item_id": "i2", "delta": "ls"}),
        json!({"type": "response.reasoning_summary_text.delta", "delta": "hm"}),
        json!({"type": "response.completed", "response": {"usage": {
            "input_tokens": 4, "output_tokens": 2,
            "input_tokens_details": {"cached_tokens": 1}}}}),
        json!({"type": "response.completed", "response": {"usage": {"input_tokens": 4, "output_tokens": 2}}}),
        json!({"type": "response.failed", "response": {"error": {"message": "nope"}}}),
        json!({"type": "unknown.event"}),
        Value::Null,
    ];
    let mut rev_state = ResponsesState::default();
    let rev_out: Vec<Value> = reverse_events
        .iter()
        .map(|event| {
            openai_responses_to_openai_response(
                if event.is_null() { None } else { Some(event) },
                &mut rev_state,
                NOW,
            )
            .unwrap_or(Value::Null)
        })
        .collect();
    out.insert("responsesReverse".into(), Value::Array(rev_out));

    // Error-first stream: `error` then `response.failed` for the same failure.
    let mut err_state = ResponsesState::default();
    let errs: Vec<Value> = [
        json!({"type": "error", "error": {"message": "boom"}}),
        json!({"type": "response.failed", "response": {"error": {"message": "boom"}}}),
        json!({"type": "error", "error": {"code": 400, "detail": "x"}}),
        Value::Null,
        Value::Null,
    ]
    .iter()
    .map(|event| {
        openai_responses_to_openai_response(
            if event.is_null() { None } else { Some(event) },
            &mut err_state,
            NOW,
        )
        .unwrap_or(Value::Null)
    })
    .collect();
    out.insert("responsesErrors".into(), Value::Array(errs));

    // --- openai-to-gemini (ADR-070) -----------------------------------------
    // Each case is replayed in JS with the SAME stubbed `crypto.randomUUID`
    // where the envelope is involved.
    type GeminiCase<'a> = (&'a str, Value);
    let gemini_cases: Vec<GeminiCase> = vec![
        (
            "m",
            json!({"messages": [{"role": "user", "content": "hi"}], "temperature": 0.5, "top_p": 1, "top_k": 2, "max_tokens": 9}),
        ),
        (
            "gemini-4-pro",
            json!({"messages": [{"role": "user", "content": "hi"}], "temperature": 0.5, "max_tokens": 9}),
        ),
        (
            "m",
            json!({"messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "hi"},
            ]}),
        ),
        (
            "m",
            json!({"messages": [{"role": "system", "content": "only"}]}),
        ),
        (
            "m",
            json!({"messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "a"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
                    {"type": "image_url", "image_url": {"url": "https://x/y.JPG?q=1"}},
                    {"type": "input_audio", "input_audio": {"data": "AAA", "format": "mp3"}},
                ]},
            ]}),
        ),
        (
            "m",
            json!({"messages": [
                {"role": "assistant", "reasoning_content": "hm", "content": "ans"},
                {"role": "user", "content": "next"},
            ]}),
        ),
        (
            "m",
            json!({"messages": [
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"type": "function", "id": "t1", "function": {"name": "f", "arguments": "{\"a\":1}"}},
                    {"type": "function", "id": "t2", "function": {"name": "g", "arguments": "{}"}},
                ]},
                {"role": "tool", "tool_call_id": "t1", "content": "r1"},
                {"role": "tool", "tool_call_id": "t2", "content": "r2"},
            ]}),
        ),
        (
            "m",
            json!({"messages": [
                {"role": "user", "content": "one"},
                {"role": "assistant", "tool_calls": [{"type": "function", "id": "dup", "function": {"name": "f", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "dup", "content": "first"},
                {"role": "assistant", "tool_calls": [{"type": "function", "id": "dup", "function": {"name": "f", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "dup", "content": "second"},
            ]}),
        ),
        (
            "m",
            json!({"messages": [{"role": "user", "content": "hi"}], "tools": [
                {"type": "function", "function": {"name": "a b", "description": "d", "parameters": {"type": "object", "properties": {"x": {"type": "string"}}}}},
                {"name": "c", "input_schema": {"type": "object", "properties": {"y": {"type": "number"}}}},
                {"type": "not_function"},
            ]}),
        ),
        (
            "m",
            json!({"messages": [{"role": "user", "content": "hi"}], "tools": [
                {"type": "function", "function": {"name": "empty", "parameters": {}}},
            ]}),
        ),
    ];
    let mut gemini_out: Vec<Value> = Vec::new();
    for (model, body) in &gemini_cases {
        let mut store = MemorySignatures::new();
        let mut context = GeminiRequestContext {
            session_id: None,
            signatures: &mut store,
            now_ms: NOW,
        };
        gemini_out.push(openai_to_gemini_request(&json!(model), body, &mut context));
    }
    out.insert("geminiRequest".into(), Value::Array(gemini_out));

    // Envelope: one CLI, one Antigravity-Gemini.
    {
        let mut store = MemorySignatures::new();
        let mut context = GeminiRequestContext {
            session_id: None,
            signatures: &mut store,
            now_ms: NOW,
        };
        let cli = openai_to_gemini_cli_request(
            &json!("m"),
            &json!({"messages": [{"role": "user", "content": "hi"}], "tools": [
                {"type": "function", "function": {"name": "f", "parameters": {"type": "object", "properties": {"x": {"type": "string"}}}}},
            ]}),
            &mut context,
        );
        out.insert(
            "geminiCliEnvelope".into(),
            wrap_in_cloud_code_envelope(
                &json!("m"),
                &cli,
                "proj-1",
                "agent-u-1",
                &json!("17"),
                false,
            ),
        );
    }
    {
        let mut store = MemorySignatures::new();
        let mut context = GeminiRequestContext {
            session_id: None,
            signatures: &mut store,
            now_ms: NOW,
        };
        let entropy = EnvelopeEntropy {
            uuid: "u-1",
            project_id: "proj-1",
            session_id: &json!("-42"),
        };
        out.insert(
            "geminiAntigravityEnvelope".into(),
            openai_to_antigravity_gemini_request(
                &json!("gemini-3-pro"),
                &json!({"messages": [{"role": "user", "content": "hi"}]}),
                &mut context,
                &entropy,
            ),
        );
    }

    println!(
        "{}",
        serde_json::to_string(&Value::Object(out)).expect("serialise")
    );
}
