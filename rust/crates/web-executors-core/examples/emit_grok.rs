//! Emits the Rust results for `tests/compat/grok-web-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Value};
use web_executors_core::grok;

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| match case["kind"].as_str().unwrap_or("") {
            "parseOpenAIMessages" => json!(grok::parse_openai_messages(
                case["messages"].as_array().cloned().unwrap_or_default().as_slice()
            )),
            "modelMap" => {
                let info = grok::model_map(case["model"].as_str().unwrap_or(""));
                json!({
                    "grokModel": info.grok_model,
                    "modelMode": info.model_mode,
                    "isThinking": info.is_thinking,
                })
            }
            "buildGrokMessage" => {
                let body = case.get("body").cloned().unwrap_or(json!({}));
                let registry = grok::ToolRegistry::build(&body);
                let messages = body
                    .get("messages")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let tool_choice = body.get("tool_choice").cloned().unwrap_or(json!("auto"));
                let manifest = registry.manifest(&tool_choice);
                let mut parts: Vec<String> = Vec::new();
                let mut last_user_source = None;
                for (index, message) in messages.iter().enumerate().rev() {
                    if message.get("role").and_then(Value::as_str) == Some("user") {
                        last_user_source = Some(index);
                        break;
                    }
                }
                let mut extracted: Vec<(String, String)> = Vec::new();
                for (index, message) in messages.iter().enumerate() {
                    let role = match message.get("role").and_then(Value::as_str).unwrap_or("user") {
                        "developer" => "system".to_string(),
                        other => other.to_string(),
                    };
                    let mut content = message
                        .get("content")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_default();
                    if role == "tool" {
                        if last_user_source.is_some_and(|last| index < last) {
                            continue;
                        }
                        let name = message.get("name").and_then(Value::as_str).unwrap_or("unknown_tool");
                        let id = message.get("tool_call_id").and_then(Value::as_str).unwrap_or("unknown_call");
                        content = format!(
                            "CLIENT TOOL RESULT from caller runtime for {name} ({id}). Use this result to answer; do not call the same tool again:\n{content}"
                        );
                    } else if role == "assistant" {
                        if last_user_source.is_some_and(|last| index < last) {
                            continue;
                        }
                        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                            let simplified: Vec<Value> = calls
                                .iter()
                                .map(|call| {
                                    json!({
                                        "id": call.get("id").cloned().unwrap_or(Value::Null),
                                        "function": call.get("function").cloned().unwrap_or(Value::Null),
                                    })
                                })
                                .collect();
                            content = [content, format!("Previous assistant tool calls: {}", Value::Array(simplified))]
                                .into_iter()
                                .filter(|part| !part.is_empty())
                                .collect::<Vec<_>>()
                                .join("\n");
                        }
                    }
                    if content.trim().is_empty() {
                        continue;
                    }
                    extracted.push((role, content));
                }
                let last_user = extracted.iter().rposition(|(role, _)| role == "user");
                for (index, (role, text)) in extracted.iter().enumerate() {
                    parts.push(if Some(index) == last_user {
                        text.clone()
                    } else {
                        format!("{role}: {text}")
                    });
                }
                if !manifest.trim().is_empty() {
                    parts.push(manifest.trim().to_string());
                }
                json!(parts.join("\n\n"))
            }
            "extractContent" => {
                let events = grok::extract_content(
                    case["body"].as_str().unwrap_or(""),
                    case["isThinking"].as_bool().unwrap_or(false),
                );
                json!(events
                    .iter()
                    .map(|event| match event {
                        grok::ContentEvent::Delta(text) => json!({"kind": "delta", "text": text}),
                        grok::ContentEvent::FullMessage(text) => {
                            json!({"kind": "fullMessage", "text": text})
                        }
                        grok::ContentEvent::Thinking(text) => {
                            json!({"kind": "thinking", "text": text})
                        }
                        grok::ContentEvent::ToolCard { card, card_id } => {
                            json!({"kind": "toolCard", "card": card, "cardId": card_id})
                        }
                        grok::ContentEvent::Error(text) => json!({"kind": "error", "text": text}),
                        grok::ContentEvent::Done { fingerprint } => {
                            json!({"kind": "done", "fingerprint": fingerprint})
                        }
                    })
                    .collect::<Vec<_>>())
            }
            "mapNativeToolCard" => {
                let registry = grok::ToolRegistry::build(&case["body"]);
                json!(grok::map_native_tool_card(
                    &case["card"],
                    case["cardId"].as_str().unwrap_or(""),
                    &registry
                ))
            }
            "parseClientToolCallMarkup" => {
                let registry = grok::ToolRegistry::build(&case["body"]);
                json!(grok::parse_client_tool_call_markup(
                    case["text"].as_str().unwrap_or(""),
                    &registry
                ))
            }
            "hasOpenToolCallMarkup" => json!(grok::has_open_tool_call_markup(
                case["text"].as_str().unwrap_or("")
            )),
            "findVideoUrl" => json!(grok::find_video_url(case["text"].as_str().unwrap_or(""))),
            "videoPayload" => json!(grok::video_payload(
                case["prompt"].as_str().unwrap_or(""),
                case["size"].as_str(),
                case["duration"].as_f64(),
            )),
            "chatPayload" => json!(grok::chat_payload(
                case["model"].as_str().unwrap_or(""),
                case["message"].as_str().unwrap_or(""),
            )),
            "imagePayload" => json!(grok::image_payload(
                case["prompt"].as_str().unwrap_or(""),
                case["size"].as_str(),
            )),
            "randomString" => json!(grok::random_string(
                case["length"].as_u64().unwrap_or(0) as usize,
                case["alphanumeric"].as_bool().unwrap_or(false),
                || 0.5,
            )),
            "toolOrder" => {
                let registry = grok::ToolRegistry::build(&case["body"]);
                let manifest = registry.manifest(&json!("auto"));
                json!(manifest
                    .lines()
                    .filter(|line| line.contains(". name: "))
                    .map(|line| {
                        line.split("name: ")
                            .nth(1)
                            .unwrap_or("")
                            .split(['(', '\n'])
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_string()
                    })
                    .collect::<Vec<_>>())
            }
            _ => Value::Null,
        })
        .collect();

    println!("{}", serde_json::to_string(&results).expect("json"));
}
