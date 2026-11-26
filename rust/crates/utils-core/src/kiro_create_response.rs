//! Port of the **pure** half of `open-sse/utils/kiroCreateResponse.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `buildKiroCreateResponseUrl(region)` | [`build_kiro_create_response_url`] |
//! | `buildKiroCreateResponseBody({body, credentials, model})` | [`build_kiro_create_response_body`] |
//! | `buildKiroCreateResponseHeaders({credentials, body})` | [`build_kiro_create_response_headers`] |
//! | `transformCreateResponseStreamToSSE(stream, model)` | **not ported** — reads a `ReadableStream` |
//!
//! `transformCreateResponseStreamToSSE` is a stream transformer (it pulls from a
//! `ReadableStream`, decodes SSE events and re-frames them). It belongs with the
//! transport work in Fase 5; nothing below depends on it.
//!
//! # Parity notes
//!
//! - The region is spliced into a hostname carrying the bearer token, so it
//!   must pass `AWS_REGION_PATTERN` **and** be a known runtime region; anything
//!   else keeps `us-east-1`.
//! - `body.conversationState.history || []` then `[...history, current]`
//!   filtered for truthiness — a missing `currentMessage` contributes nothing.
//! - `...(cond ? {k} : {})` spreads are reproduced by only inserting the key
//!   when the condition holds, so a false condition leaves the key **absent**,
//!   never `null`.
//! - `JSON.stringify(c.input ?? {})` for an argument that is not a string.

use serde_json::{json, Map, Value};

use crate::sse::SSE_DONE;

/// `KIRO_RESPONSES_DEFAULT_HOST`.
pub const KIRO_RESPONSES_DEFAULT_HOST: &str = "https://runtime.us-east-1.kiro.dev/v1/responses";

/// `KIRO_IDE_ACP_USER_AGENT`.
pub const KIRO_IDE_ACP_USER_AGENT: &str = "KiroIDE-1.4.154-KiroIDE/acp-client";

/// `AWS_REGION_PATTERN` — `/^[a-z0-9][a-z0-9-]{0,30}$/`.
pub fn is_aws_region(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 31 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// The runtime regions the URL builder accepts.
const KIRO_RUNTIME_REGIONS: [&str; 2] = ["us-east-1", "eu-central-1"];

/// `buildKiroCreateResponseUrl(region = "us-east-1")`.
pub fn build_kiro_create_response_url(region: Option<&str>) -> String {
    // `typeof region === "string" ? region.trim() : ""`
    let requested = region.map(str::trim).unwrap_or("");
    let resolved = if is_aws_region(requested) && KIRO_RUNTIME_REGIONS.contains(&requested) {
        requested
    } else {
        "us-east-1"
    };
    format!("https://runtime.{resolved}.kiro.dev/v1/responses")
}

/// The credentials fields `buildKiroCreateResponseBody` reads.
pub struct CreateResponseCredentials<'a> {
    pub profile_arn: Option<&'a str>,
}

/// `(r.content || []).map((p) => p.text ?? "").join("\n")`.
fn join_tool_result_text(content: Option<&Value>) -> String {
    let Some(items) = content.and_then(Value::as_array) else {
        // `(undefined || [])` and `(null || [])` both yield an empty array.
        return String::new();
    };
    items
        .iter()
        .map(|part| match part.get("text") {
            // `p.text ?? ""` — only null/undefined fall back, so `false` or `0`
            // would survive; those cannot appear in a result part, and `""` is
            // the faithful rendering of the two shapes that can.
            Some(Value::String(text)) => text.clone(),
            Some(other) => js_number_core_string(other),
            None => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `String(value)` for the non-string shapes a `text` field could hold.
fn js_number_core_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_core::js_number_to_string(n),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_number_core_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// `str(v)` — a non-empty string, else `undefined`.
fn non_empty_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// `buildKiroCreateResponseBody({ body, credentials, model })`.
pub fn build_kiro_create_response_body(
    body: &Value,
    credentials: Option<&CreateResponseCredentials<'_>>,
    model: &Value,
) -> Value {
    let cs = body.get("conversationState");
    let current = cs.and_then(|state| state.get("currentMessage"));
    let history = cs
        .and_then(|state| state.get("history"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut turns: Vec<&Value> = history.iter().collect();
    // `[...history, current].filter(Boolean)` — a null current contributes nothing.
    if let Some(current) = current.filter(|value| js_truthy(value)) {
        turns.push(current);
    }

    let mut input: Vec<Value> = Vec::new();
    for turn in &turns {
        if let Some(u) = turn
            .get("userInputMessage")
            .filter(|value| js_truthy(value))
        {
            // 1. Tool result outputs.
            let tool_results = u
                .get("userInputMessageContext")
                .and_then(|context| context.get("toolResults"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for r in &tool_results {
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": r.get("toolUseId").cloned().unwrap_or(Value::Null),
                    "output": join_tool_result_text(r.get("content")),
                }));
            }

            // 2. Input images.
            let images: Vec<Value> = u
                .get("images")
                .and_then(Value::as_array)
                .map(|images| {
                    images
                        .iter()
                        .filter(|img| {
                            img.get("source")
                                .and_then(|source| source.get("bytes"))
                                .is_some_and(js_truthy)
                        })
                        .map(|img| {
                            let format = img
                                .get("format")
                                .filter(|value| js_truthy(value))
                                .map(js_number_core_string)
                                .unwrap_or_else(|| "png".to_string())
                                .to_lowercase();
                            let bytes = img
                                .get("source")
                                .and_then(|source| source.get("bytes"))
                                .cloned()
                                .unwrap_or(Value::Null);
                            json!({
                                "type": "input_image",
                                // `String(img.source.bytes)` inside a template literal.
                                "image_url": format!(
                                    "data:image/{format};base64,{}",
                                    js_number_core_string(&bytes)
                                ),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            // 3. User content.
            let text = u
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !images.is_empty() {
                let mut content: Vec<Value> = Vec::new();
                if !text.is_empty() {
                    content.push(json!({"type": "input_text", "text": text}));
                }
                content.extend(images);
                input.push(json!({"role": "user", "content": content}));
            } else if !text.is_empty() {
                input.push(json!({"role": "user", "content": text}));
            }
        }

        if let Some(m) = turn
            .get("assistantResponseMessage")
            .filter(|value| js_truthy(value))
        {
            if let Some(content) = m.get("content").and_then(Value::as_str) {
                if !content.is_empty() {
                    input.push(json!({"role": "assistant", "content": content}));
                }
            }
            let tool_uses = m
                .get("toolUses")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for c in &tool_uses {
                let arguments = match c.get("input") {
                    Some(Value::String(text)) => Value::String(text.clone()),
                    other => Value::String(js_number_core::js_json_stringify(
                        &other
                            .cloned()
                            .unwrap_or(Value::Null)
                            .clone()
                            .into_owned_or_object(),
                    )),
                };
                input.push(json!({
                    "type": "function_call",
                    "call_id": c.get("toolUseId").cloned().unwrap_or(Value::Null),
                    "name": c.get("name").cloned().unwrap_or(Value::Null),
                    "arguments": arguments,
                }));
            }
        }
    }

    // Tool specifications from the current message context.
    let mut tools: Vec<Value> = Vec::new();
    let raw_tools = current
        .and_then(|c| c.get("userInputMessage"))
        .and_then(|u| u.get("userInputMessageContext"))
        .and_then(|context| context.get("tools"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for t in &raw_tools {
        let Some(s) = t.get("toolSpecification").filter(|value| js_truthy(value)) else {
            continue;
        };
        let Some(name) = s.get("name").filter(|value| js_truthy(value)) else {
            continue;
        };
        tools.push(json!({
            "type": "function",
            "name": name,
            "description": s.get("description").cloned().unwrap_or_else(|| json!("")),
            "parameters": s
                .get("inputSchema")
                .and_then(|schema| schema.get("json"))
                .cloned()
                .unwrap_or_else(|| json!({})),
        }));
    }

    // Thinking / reasoning configuration.
    let mut reasoning: Option<Value> = None;
    if let Some(f) = body
        .get("additionalModelRequestFields")
        .filter(|value| value.is_object())
    {
        let kind = non_empty_string(f.get("thinking").and_then(|t| t.get("type")));
        let effort = non_empty_string(f.get("output_config").and_then(|c| c.get("effort")))
            .or_else(|| non_empty_string(f.get("reasoning").and_then(|r| r.get("effort"))));
        let summary = non_empty_string(f.get("thinking").and_then(|t| t.get("display")));
        if kind.is_some() || effort.is_some() || summary.is_some() {
            let mut object = Map::new();
            if let Some(kind) = kind {
                object.insert("type".into(), Value::String(kind));
            }
            if let Some(effort) = effort {
                object.insert("effort".into(), Value::String(effort));
            }
            if let Some(summary) = summary {
                object.insert("summary".into(), Value::String(summary));
            }
            reasoning = Some(Value::Object(object));
        }
    }

    let profile_arn = non_empty_string(body.get("profileArn")).or_else(|| {
        credentials
            .and_then(|c| c.profile_arn)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    });
    let conversation_id = cs
        .and_then(|state| state.get("conversationId"))
        .filter(|value| js_truthy(value))
        .cloned();

    let mut metadata = Map::new();
    metadata.insert("kiro:agent_mode".into(), json!("vibe"));
    if let Some(conversation_id) = conversation_id {
        metadata.insert("kiro:conversation_id".into(), conversation_id);
    }

    let resolved_model = current
        .and_then(|c| c.get("userInputMessage"))
        .and_then(|u| u.get("modelId"))
        .filter(|value| js_truthy(value))
        .cloned()
        .unwrap_or_else(|| model.clone());

    let origin = current
        .and_then(|c| c.get("userInputMessage"))
        .and_then(|u| u.get("origin"))
        .filter(|value| js_truthy(value))
        .cloned()
        .unwrap_or_else(|| json!("AI_EDITOR"));

    let mut out = Map::new();
    out.insert("model".into(), resolved_model);
    out.insert("input".into(), Value::Array(input));
    if !tools.is_empty() {
        out.insert("tools".into(), Value::Array(tools));
    }
    out.insert("stream".into(), json!(true));
    out.insert("origin".into(), origin);
    if let Some(profile_arn) = profile_arn {
        out.insert("profileArn".into(), Value::String(profile_arn));
    }
    out.insert("metadata".into(), Value::Object(metadata));
    if let Some(reasoning) = reasoning {
        out.insert("reasoning".into(), reasoning);
    }
    Value::Object(out)
}

/// The credentials fields `buildKiroCreateResponseHeaders` reads.
pub struct CreateResponseHeaderCredentials<'a> {
    pub access_token: Option<&'a str>,
    pub api_key: Option<&'a str>,
    pub auth_method: Option<&'a str>,
    pub profile_arn: Option<&'a str>,
}

/// `buildKiroCreateResponseHeaders({ credentials, body })`.
///
/// Returned in the source's insertion order: a header-map comparison therefore
/// also checks the order.
pub fn build_kiro_create_response_headers(
    credentials: Option<&CreateResponseHeaderCredentials<'_>>,
    body: Option<&Value>,
) -> Vec<(&'static str, String)> {
    // `credentials?.accessToken || credentials?.apiKey || ""`
    let token = credentials
        .and_then(|c| {
            c.access_token
                .filter(|t| !t.is_empty())
                .or(c.api_key.filter(|k| !k.is_empty()))
        })
        .unwrap_or("");
    let auth_method = credentials.and_then(|c| c.auth_method);
    let profile_arn = credentials
        .and_then(|c| c.profile_arn.filter(|p| !p.is_empty()))
        .or_else(|| {
            body.and_then(|b| b.get("profileArn"))
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
        });

    let mut headers: Vec<(&'static str, String)> = vec![
        ("Content-Type", "application/json".to_string()),
        ("Authorization", format!("Bearer {token}")),
        ("x-amzn-kiro-origin", "AI_EDITOR".to_string()),
        ("x-amzn-codewhisperer-optout", "true".to_string()),
        ("User-Agent", KIRO_IDE_ACP_USER_AGENT.to_string()),
        ("x-amzn-kiro-attempt", "1;max=3".to_string()),
    ];

    if let Some(profile_arn) = profile_arn {
        headers.push(("x-amzn-kiro-profile", profile_arn.to_string()));
    }

    let has_api_key = credentials.is_some_and(|c| {
        c.api_key.is_some_and(|key| !key.is_empty())
            || c.access_token.is_some_and(|token| !token.is_empty())
    });
    if auth_method == Some("api_key") && has_api_key {
        headers.push(("TokenType", "API_KEY".to_string()));
    } else if auth_method == Some("external_idp") {
        headers.push(("TokenType", "EXTERNAL_IDP".to_string()));
    }

    if let Some(token) = credentials.and_then(|c| c.access_token.filter(|t| !t.is_empty())) {
        headers.push(("x-amz-sso-bearer", token.to_string()));
    }

    headers
}

/// `JSON.stringify(x ?? {})` over an `Option<&Value>`.
trait IntoOwnedOrObject {
    fn into_owned_or_object(self) -> Value;
}

impl IntoOwnedOrObject for Value {
    fn into_owned_or_object(self) -> Value {
        if self.is_null() {
            json!({})
        } else {
            self
        }
    }
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `SSE_DONE`, re-exported for the stream half's future caller.
pub const CREATE_RESPONSE_STREAM_DONE: &str = SSE_DONE;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_url_only_accepts_a_known_runtime_region() {
        assert_eq!(
            build_kiro_create_response_url(None),
            KIRO_RESPONSES_DEFAULT_HOST
        );
        assert_eq!(
            build_kiro_create_response_url(Some("eu-central-1")),
            "https://runtime.eu-central-1.kiro.dev/v1/responses"
        );
        // Valid pattern, not a runtime region.
        assert_eq!(
            build_kiro_create_response_url(Some("ap-south-1")),
            KIRO_RESPONSES_DEFAULT_HOST
        );
        // Invalid pattern.
        assert_eq!(
            build_kiro_create_response_url(Some("EU-CENTRAL-1")),
            KIRO_RESPONSES_DEFAULT_HOST
        );
        // Trimmed before validation.
        assert_eq!(
            build_kiro_create_response_url(Some("  us-east-1  ")),
            KIRO_RESPONSES_DEFAULT_HOST
        );
    }

    #[test]
    fn the_region_pattern_matches_the_source() {
        assert!(is_aws_region("us-east-1"));
        assert!(is_aws_region("a"));
        assert!(is_aws_region("0"));
        assert!(!is_aws_region(""));
        assert!(!is_aws_region("-a"));
        assert!(!is_aws_region("A"));
        assert!(!is_aws_region("a b"));
        // 32 chars is past `{0,30}` after the first character.
        assert!(!is_aws_region(&"a".repeat(32)));
        assert!(is_aws_region(&"a".repeat(31)));
    }

    #[test]
    fn the_body_maps_tool_results_images_and_text() {
        let body = json!({
            "conversationState": {
                "conversationId": "c1",
                "currentMessage": {"userInputMessage": {
                    "content": "hello",
                    "modelId": "claude-sonnet-4.5",
                    "origin": "AI_EDITOR",
                    "images": [{"format": "PNG", "source": {"bytes": "QUJD"}}],
                    "userInputMessageContext": {
                        "toolResults": [{"toolUseId": "t1", "content": [{"text": "a"}, {"text": "b"}]}],
                        "tools": [{"toolSpecification": {"name": "f", "inputSchema": {"json": {"type": "object"}}}}],
                    },
                }},
                "history": [],
            }
        });
        let out = build_kiro_create_response_body(&body, None, &json!("fallback"));
        assert_eq!(out["model"], json!("claude-sonnet-4.5"));
        assert_eq!(out["origin"], json!("AI_EDITOR"));
        assert_eq!(out["stream"], json!(true));
        assert_eq!(out["metadata"]["kiro:agent_mode"], json!("vibe"));
        assert_eq!(out["metadata"]["kiro:conversation_id"], json!("c1"));
        assert_eq!(out["input"][0]["type"], json!("function_call_output"));
        assert_eq!(out["input"][0]["output"], json!("a\nb"));
        // The image forces the array form, with the text first and format lowercased.
        assert_eq!(out["input"][1]["role"], json!("user"));
        assert_eq!(
            out["input"][1]["content"][0],
            json!({"type": "input_text", "text": "hello"})
        );
        assert_eq!(
            out["input"][1]["content"][1],
            json!({"type": "input_image", "image_url": "data:image/png;base64,QUJD"})
        );
        assert_eq!(out["tools"][0]["name"], json!("f"));
        assert_eq!(out["tools"][0]["description"], json!(""));
    }

    #[test]
    fn a_turn_without_images_keeps_content_as_a_plain_string() {
        let body = json!({
            "conversationState": {"currentMessage": {"userInputMessage": {"content": "hi"}}}
        });
        let out = build_kiro_create_response_body(&body, None, &json!("m"));
        assert_eq!(out["input"][0], json!({"role": "user", "content": "hi"}));
    }

    #[test]
    fn optional_keys_are_absent_not_null_when_the_condition_fails() {
        let body = json!({"conversationState": {"currentMessage": {"userInputMessage": {"content": "x"}}}});
        let out = build_kiro_create_response_body(&body, None, &json!("fallback-model"));
        assert!(out.get("tools").is_none(), "no empty tools array");
        assert!(out.get("profileArn").is_none());
        assert!(out.get("reasoning").is_none());
        // No conversationId -> the metadata key is absent.
        assert!(out["metadata"].get("kiro:conversation_id").is_none());
        // The model falls back to the caller's.
        assert_eq!(out["model"], json!("fallback-model"));
        assert_eq!(out["origin"], json!("AI_EDITOR"), "origin defaults");
    }

    #[test]
    fn an_assistant_turn_emits_text_and_function_calls() {
        let body = json!({
            "conversationState": {
                "currentMessage": {"userInputMessage": {"content": "q"}},
                "history": [{"assistantResponseMessage": {
                    "content": "thinking",
                    "toolUses": [
                        {"toolUseId": "t1", "name": "f", "input": {"a": 1}},
                        {"toolUseId": "t2", "name": "g", "input": "{\"b\":2}"},
                    ],
                }}],
            }
        });
        let out = build_kiro_create_response_body(&body, None, &json!("m"));
        let input = out["input"].as_array().unwrap();
        assert_eq!(
            input[0],
            json!({"role": "assistant", "content": "thinking"})
        );
        assert_eq!(input[1]["type"], json!("function_call"));
        assert_eq!(
            input[1]["arguments"],
            json!("{\"a\":1}"),
            "object stringified"
        );
        assert_eq!(
            input[2]["arguments"],
            json!("{\"b\":2}"),
            "string passed through"
        );
    }

    #[test]
    fn reasoning_is_built_from_the_first_available_spellings() {
        let body = json!({
            "additionalModelRequestFields": {
                "thinking": {"type": "enabled", "display": "summarized"},
                "output_config": {"effort": "high"},
                "reasoning": {"effort": "low"},
            },
            "conversationState": {"currentMessage": {"userInputMessage": {"content": "x"}}},
        });
        let out = build_kiro_create_response_body(&body, None, &json!("m"));
        assert_eq!(
            out["reasoning"],
            json!({"type": "enabled", "effort": "high", "summary": "summarized"}),
            "output_config.effort wins over reasoning.effort"
        );

        // Only `reasoning.effort` is present.
        let only_reasoning = json!({
            "additionalModelRequestFields": {"reasoning": {"effort": "low"}},
            "conversationState": {"currentMessage": {"userInputMessage": {"content": "x"}}},
        });
        let out = build_kiro_create_response_body(&only_reasoning, None, &json!("m"));
        assert_eq!(out["reasoning"], json!({"effort": "low"}));

        // Empty strings are `undefined` for `str()`.
        let blanks = json!({
            "additionalModelRequestFields": {"thinking": {"type": ""}},
            "conversationState": {"currentMessage": {"userInputMessage": {"content": "x"}}},
        });
        let out = build_kiro_create_response_body(&blanks, None, &json!("m"));
        assert!(out.get("reasoning").is_none());
    }

    #[test]
    fn a_body_profile_arn_wins_over_the_credential_one() {
        let credentials = CreateResponseCredentials {
            profile_arn: Some("arn:cred"),
        };
        let with_both = json!({
            "profileArn": "arn:body",
            "conversationState": {"currentMessage": {"userInputMessage": {"content": "x"}}},
        });
        let out = build_kiro_create_response_body(&with_both, Some(&credentials), &json!("m"));
        assert_eq!(out["profileArn"], json!("arn:body"));

        let without_body = json!({"conversationState": {"currentMessage": {"userInputMessage": {"content": "x"}}}});
        let out = build_kiro_create_response_body(&without_body, Some(&credentials), &json!("m"));
        assert_eq!(out["profileArn"], json!("arn:cred"));
    }

    #[test]
    fn a_missing_conversation_state_still_produces_a_body() {
        let out = build_kiro_create_response_body(&json!({}), None, &json!("m"));
        assert_eq!(out["input"], json!([]));
        assert_eq!(out["model"], json!("m"));
        assert_eq!(out["metadata"], json!({"kiro:agent_mode": "vibe"}));
    }

    #[test]
    fn headers_follow_the_source_order_and_auth_rules() {
        let credentials = CreateResponseHeaderCredentials {
            access_token: Some("AT"),
            api_key: None,
            auth_method: Some("api_key"),
            profile_arn: None,
        };
        let headers = build_kiro_create_response_headers(Some(&credentials), None);
        let names: Vec<&str> = headers.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            [
                "Content-Type",
                "Authorization",
                "x-amzn-kiro-origin",
                "x-amzn-codewhisperer-optout",
                "User-Agent",
                "x-amzn-kiro-attempt",
                "TokenType",
                "x-amz-sso-bearer",
            ]
        );
        assert_eq!(headers[1].1, "Bearer AT");
        assert_eq!(headers[6].1, "API_KEY");
    }

    #[test]
    fn external_idp_marks_its_token_type_without_a_profile() {
        let credentials = CreateResponseHeaderCredentials {
            access_token: Some("AT"),
            api_key: None,
            auth_method: Some("external_idp"),
            profile_arn: Some("arn:x"),
        };
        let headers = build_kiro_create_response_headers(Some(&credentials), None);
        assert_eq!(
            headers
                .iter()
                .find(|(name, _)| *name == "TokenType")
                .map(|(_, value)| value.as_str()),
            Some("EXTERNAL_IDP")
        );
        assert_eq!(
            headers
                .iter()
                .find(|(name, _)| *name == "x-amzn-kiro-profile")
                .map(|(_, value)| value.as_str()),
            Some("arn:x")
        );
    }

    #[test]
    fn the_profile_arn_falls_back_to_the_body() {
        let credentials = CreateResponseHeaderCredentials {
            access_token: Some("AT"),
            api_key: None,
            auth_method: None,
            profile_arn: None,
        };
        let body = json!({"profileArn": "arn:body"});
        let headers = build_kiro_create_response_headers(Some(&credentials), Some(&body));
        assert_eq!(
            headers
                .iter()
                .find(|(name, _)| *name == "x-amzn-kiro-profile")
                .map(|(_, value)| value.as_str()),
            Some("arn:body")
        );
    }

    #[test]
    fn a_missing_token_still_emits_an_empty_bearer() {
        let headers = build_kiro_create_response_headers(None, None);
        assert_eq!(headers[1].1, "Bearer ");
        assert!(!headers.iter().any(|(name, _)| *name == "TokenType"));
    }
}
