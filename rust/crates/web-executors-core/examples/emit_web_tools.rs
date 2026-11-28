//! Emits the Rust results for `tests/compat/web-tools-crosscheck.mjs`.
//!
//! Reads a JSON array of cases on stdin and prints a JSON array of results, so
//! the JS side can diff the two directly. Every case names the JS function it
//! exercises; nothing here re-derives an expected value.

use std::io::Read;

use serde_json::{json, Value};
use web_executors_core::chatgpt;
use web_executors_core::web_tools;

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| {
            let kind = case["kind"].as_str().unwrap_or("");
            let nonce = case["nonce"].as_str().unwrap_or("");
            match kind {
                "sentinelHash" => {
                    json!(chatgpt::sentinel_hash(case["input"].as_str().unwrap_or("")))
                }
                "fingerprint" => {
                    let picks: Vec<f64> = case["picks"]
                        .as_array()
                        .map(|a| a.iter().filter_map(Value::as_f64).collect())
                        .unwrap_or_default();
                    let input = chatgpt::FingerprintInput {
                        user_agent: case["userAgent"].as_str().unwrap_or("").to_string(),
                        now_ms: case["nowMs"].as_i64().unwrap_or(0),
                        offset_minutes: case["offsetMinutes"].as_i64().unwrap_or(0) as i32,
                        uuid: case["uuid"].as_str().unwrap_or("").to_string(),
                        choice: chatgpt::FingerprintChoice { picks },
                    };
                    let slots = chatgpt::build_fingerprint(&input);
                    json!({"len": slots.len(), "slots": slots})
                }
                "prepareToken" => {
                    let picks: Vec<f64> = case["picks"]
                        .as_array()
                        .map(|a| a.iter().filter_map(Value::as_f64).collect())
                        .unwrap_or_default();
                    let input = chatgpt::FingerprintInput {
                        user_agent: case["userAgent"].as_str().unwrap_or("").to_string(),
                        now_ms: case["nowMs"].as_i64().unwrap_or(0),
                        offset_minutes: case["offsetMinutes"].as_i64().unwrap_or(0) as i32,
                        uuid: case["uuid"].as_str().unwrap_or("").to_string(),
                        choice: chatgpt::FingerprintChoice { picks },
                    };
                    json!(chatgpt::build_prepare_token(&input))
                }
                "encodedItem" => {
                    let events = chatgpt::parse_encoded_item(case["text"].as_str().unwrap_or(""));
                    json!(events
                        .iter()
                        .map(|e| json!({
                            "event": e.event,
                            "data": e.data,
                            "done": e.done,
                            "hasJson": e.json.is_some(),
                        }))
                        .collect::<Vec<_>>())
                }
                "delta" => {
                    let mut decoder = chatgpt::DeltaDecoder::new();
                    let mut error = Value::Null;
                    for item in case["items"].as_array().cloned().unwrap_or_default() {
                        if let Err(message) = decoder.ingest(item.as_str().unwrap_or("")) {
                            error = json!(message);
                            break;
                        }
                    }
                    json!({"snapshot": decoder.snapshot(), "error": error})
                }
                "finishedText" => {
                    let document = case.get("document").cloned().unwrap_or(Value::Null);
                    match chatgpt::finished_assistant_text(&document) {
                        Some(turn) => json!({"text": turn.text, "error": turn.error_text}),
                        None => Value::Null,
                    }
                }
                "conversationId" => json!(chatgpt::conversation_id_from_sse(
                    case["text"].as_str().unwrap_or("")
                )),
                "imageIds" => {
                    let (files, sediments, conversation) =
                        chatgpt::collect_image_ids(case["text"].as_str().unwrap_or(""));
                    json!({"files": files, "sediments": sediments, "conversation": conversation})
                }
                "imageDimensions" => {
                    let bytes: Vec<u8> = case["bytes"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_u64)
                                .map(|n| n as u8)
                                .collect()
                        })
                        .unwrap_or_default();
                    json!({
                        "format": chatgpt::sniff_image_format(&bytes),
                        "dimensions": chatgpt::sniff_image_dimensions(&bytes)
                            .map(|(w, h)| json!([w, h])),
                    })
                }
                "storageState" => {
                    let raw = case["raw"].as_str().unwrap_or("");
                    match chatgpt::storage_state_from_cookie_header(raw) {
                        Ok(state) => json!({
                            "ok": true,
                            "cookies": state.cookies.iter().map(|c| json!({
                                "name": c.name, "value": c.value, "domain": c.domain,
                                "path": c.path, "expires": c.expires,
                                "httpOnly": c.http_only, "secure": c.secure,
                                "sameSite": c.same_site,
                            })).collect::<Vec<_>>(),
                        }),
                        Err(message) => json!({"ok": false, "error": message}),
                    }
                }
                "selection" => {
                    let body = case.get("body").cloned().unwrap_or(json!({}));
                    match chatgpt::resolve_selection(case["model"].as_str().unwrap_or(""), &body) {
                        Ok(chatgpt::Selection::Free { think_enabled }) => {
                            json!({"kind": "free", "thinkEnabled": think_enabled})
                        }
                        Ok(chatgpt::Selection::Picker {
                            model_label,
                            effort_index,
                        }) => json!({
                            "kind": "picker",
                            "modelLabel": model_label,
                            "effortIndex": effort_index,
                        }),
                        Err(message) => json!({"error": message}),
                    }
                }
                "adapterStatus" => json!(chatgpt::status_for_adapter_error(
                    case["message"].as_str().unwrap_or("")
                )),
                "httpPrompt" => {
                    let body = case.get("body").cloned().unwrap_or(json!({}));
                    match chatgpt::build_http_prompt(&body, nonce) {
                        Ok(prompt) => {
                            json!({"prompt": prompt.prompt, "hasTools": prompt.has_tools})
                        }
                        Err(message) => json!({"error": message}),
                    }
                }
                "toolNames" => {
                    let names = web_tools::requested_tool_names(&case["tools"]);
                    json!(names
                        .iter()
                        .map(|n| json!([n.original, n.normalized]))
                        .collect::<Vec<_>>())
                }
                "resolveName" => {
                    let names = web_tools::requested_tool_names(&case["tools"]);
                    json!(web_tools::resolve_requested_tool_name(
                        case["emitted"].as_str().unwrap_or(""),
                        &names
                    ))
                }
                "serializeTools" => {
                    json!(web_tools::serialize_tools_to_prompt(&case["tools"], nonce))
                }
                "prepareToolMessages" => {
                    let messages: Vec<Value> =
                        case["messages"].as_array().cloned().unwrap_or_default();
                    let prepared =
                        web_tools::prepare_tool_messages(&case["body"], &messages, nonce);
                    json!({
                        "hasTools": prepared.has_tools,
                        "messages": prepared.effective_messages,
                    })
                }
                "parseToolCalls" => {
                    let parsed = web_tools::parse_tool_calls_from_text(
                        case["text"].as_str().unwrap_or(""),
                        case["idSeed"].as_str().unwrap_or("call"),
                        &case["tools"],
                        nonce,
                    );
                    json!({"content": parsed.content, "toolCalls": parsed.tool_calls})
                }
                "toolAwareResult" => {
                    let result = web_tools::build_tool_aware_result(
                        case["text"].as_str().unwrap_or(""),
                        &case["tools"],
                        case["idSeed"].as_str().unwrap_or("call"),
                        case["now"].as_i64().unwrap_or(0),
                        nonce,
                    );
                    json!({
                        "content": result.content,
                        "toolCalls": result.tool_calls,
                        "finishReason": result.finish_reason,
                    })
                }
                "looseJson" => json!(web_tools::parse_loose_json_object(
                    case["text"].as_str().unwrap_or("")
                )),
                _ => Value::Null,
            }
        })
        .collect();

    println!("{}", serde_json::to_string(&results).expect("json"));
}
