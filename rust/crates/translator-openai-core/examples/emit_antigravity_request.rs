//! Emits `antigravityToOpenAIRequest` results for
//! `tests/compat/translator-antigravity-request-crosscheck.mjs`.

use serde_json::{json, Value};
use translator_openai_core::antigravity_request::antigravity_to_openai_request;

fn main() {
    let cases: Vec<(Value, Value, Option<Value>)> = vec![
        // A full envelope: generationConfig (max output + sampling + thinking),
        // systemInstruction, text/thought/signed-text parts, a functionCall and
        // two functionResponses, and functionDeclarations with uppercase types.
        (
            json!("gemini-3-pro"),
            json!({
                "project": "p",
                "model": "gemini-3-pro",
                "userAgent": "antigravity",
                "requestId": "agent-x",
                "request": {
                    "sessionId": "-1",
                    "contents": [
                        {"role": "user", "parts": [{"text": "hi"}]},
                        {"role": "model", "parts": [
                            {"thought": true, "text": "let me think"},
                            {"thoughtSignature": "sig", "text": "Answer."},
                            {"functionCall": {"name": "read_file", "args": {"path": "/a"}}},
                        ]},
                        {"role": "user", "parts": [
                            {"functionResponse": {"name": "read_file", "response": {"result": "content"}}},
                            {"functionResponse": {"id": "explicit", "name": "other", "response": {"other": 1}}},
                        ]},
                    ],
                    "systemInstruction": {"role": "user", "parts": [{"text": "be brief"}, {"text": 5}, {"noText": 1}]},
                    "tools": [{"functionDeclarations": [
                        {"name": "read_file", "description": "read",
                         "parameters": {"type": "OBJECT", "properties": {
                             "path": {"type": "STRING", "enumDescriptions": ["a"]},
                             "nested": {"type": "Array", "items": {"type": "NUMBER"}},
                         }}},
                        {"name": "bare"},
                    ]}],
                    "generationConfig": {
                        "maxOutputTokens": 4096,
                        "temperature": 0.4,
                        "topP": 0.9,
                        "topK": 40,
                        "thinkingConfig": {"thinkingBudget": 4096},
                    },
                },
            }),
            Some(json!(true)),
        ),
        // A bare request object (no `request` wrapper) and falsy guards:
        // temperature/topP/topK null are kept (`!== undefined`), a zero budget
        // yields no effort, and empty parts produce no message.
        (
            json!("m"),
            json!({
                "contents": [
                    {"role": "user", "parts": []},
                    {"role": "model", "parts": [{"text": ""}]},
                    {"role": "system", "parts": [{"text": "as-is role"}]},
                    {"parts": [{"text": "no role"}]},
                ],
                "systemInstruction": "plain string",
                "generationConfig": {
                    "maxOutputTokens": 0,
                    "temperature": null,
                    "topP": null,
                    "topK": 0,
                    "thinkingConfig": {"thinkingBudget": 0},
                },
            }),
            None,
        ),
        // One part producing BOTH text and a call (no `continue` between the
        // branches), inlineData images, and a response with no `result`.
        (
            json!("m"),
            json!({
                "request": {
                    "contents": [
                        {"role": "user", "parts": [
                            {"text": "look", "inlineData": {"mimeType": "image/png", "data": "QUJD"}},
                            {"inlineData": {"data": "no mime"}},
                            {"text": "and call", "functionCall": {"id": "c1", "name": "f", "args": {}}},
                        ]},
                        {"role": "model", "parts": [
                            {"functionCall": {"name": "g"}},
                        ]},
                        {"role": "user", "parts": [
                            {"functionResponse": {"id": "c1", "name": "f", "response": {"plain": true}}},
                            {"functionResponse": {"name": "g", "response": "text payload"}},
                            {"functionResponse": {"name": "h"}},
                        ]},
                    ],
                    "tools": [{"functionDeclarations": []}, {}, {"noDeclarations": 1}],
                    "generationConfig": {"maxOutputTokens": 100, "tools": "ignored"},
                },
            }),
            Some(json!(false)),
        ),
        // Schema edge cases: array schema, empty properties, enumDescriptions at
        // several depths, and a properties value that is a string.
        (
            json!("m"),
            json!({
                "request": {
                    "contents": [],
                    "tools": [{"functionDeclarations": [
                        {"name": "a", "parameters": {}},
                        {"name": "b", "parameters": {"type": "object", "properties": {}, "enumDescriptions": ["x"]}},
                        {"name": "c", "parameters": [{"type": "STRING"}]},
                        {"name": "d", "parameters": {"type": "object", "properties": "ab"}},
                        {"name": "e", "parameters": {"type": 5, "items": {"type": "BOOLEAN", "enumDescriptions": ["y"]}}},
                    ]}],
                },
            }),
            Some(json!(true)),
        ),
        // `body.request` truthy but not an object, and neither is `body`.
        (json!("m"), json!({"request": "string"}), None),
        (json!("m"), json!({}), Some(json!(true))),
        // Falsy `request` falls back to `body`; thoughts that are not `=== true`
        // are not thinking; a signature with no `text` key is not a text block;
        // a call/response with no name yields `call_undefined`.
        (
            json!("m"),
            json!({
                "request": null,
                "contents": [
                    {"role": "model", "parts": [
                        {"thought": 1, "text": "not thinking"},
                        {"thought": true},
                        {"thoughtSignature": "sig"},
                        {"functionCall": {}},
                    ]},
                    {"role": "user", "parts": [
                        {"functionResponse": {}},
                    ]},
                    {"role": "model", "parts": "not an array"},
                    {"role": "user"},
                ],
            }),
            Some(json!(true)),
        ),
        // String/number inputs where the source coerces or stringifies.
        (
            json!("m"),
            json!({
                "request": {
                    "generationConfig": {
                        "maxOutputTokens": "500",
                        "thinkingConfig": {"thinkingBudget": "9000"},
                    },
                    "contents": [
                        {"role": "user", "parts": [
                            {"text": 0},
                            {"text": null},
                            {"inlineData": {"mimeType": 5, "data": null}},
                        ]},
                    ],
                    "tools": ["not a tool", {"functionDeclarations": [{"name": "x", "parameters": {"type": "object"}}]}],
                },
            }),
            Some(json!(true)),
        ),
        // `tools` is used by `adjustMaxTokens`'s floor through the envelope's
        // own `req.tools` — a non-empty array lifts max_tokens to 32000.
        (
            json!("m"),
            json!({
                "request": {
                    "generationConfig": {"maxOutputTokens": 1000},
                    "tools": [{"functionDeclarations": [{"name": "f"}]}],
                    "contents": [],
                },
            }),
            None,
        ),
    ];

    let out: Vec<Value> = cases
        .iter()
        .map(|(model, body, stream)| antigravity_to_openai_request(model, body, stream.as_ref()))
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "antigravityToOpenai": out })).expect("serialisable")
    );
}
