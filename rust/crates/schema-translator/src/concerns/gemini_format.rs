//! Port of the pure half of `open-sse/translator/formats/gemini.js` (ADR-068).
//!
//! | JS | Rust |
//! |---|---|
//! | `convertOpenAIContentToParts(content)` | [`convert_openai_content_to_parts`] |
//! | `extractTextContent(content, separator)` | [`extract_text_content`] |
//! | `tryParseJSON(str)` | [`try_parse_json`] |
//! | `cleanJSONSchemaForAntigravity(schema)` | [`clean_json_schema_for_antigravity`] |
//! | `normalizeGeminiContents(contents, model)` | [`normalize_gemini_contents`] |
//! | `sanitizeFunctionResponsePayload(value)` | [`sanitize_function_response_payload`] |
//! | `DEFAULT_SAFETY_SETTINGS` | [`default_safety_settings`] |
//!
//! **Not ported here:** `generateRequestId`/`generateSessionId`/
//! `generateProjectId` — they read `crypto.randomUUID()` and `Math.random()`;
//! the caller supplies those strings (same convention as `claude-cloak-core`).
//!
//! Everything below mutates a `Value` in place where the source mutates its
//! argument, and key order is preserved because the cleaned schema is serialised
//! into the upstream request body.
//!
//! The keyword strip list and all six schema phases are transcribed literally,
//! including the ordering quirks: `convertEnumValuesToStrings` runs **before**
//! the `const` → `enum` conversion result is seen by it only for the same node,
//! `enforceTypeConstraints` recurses **first** and strips afterwards, and
//! `addPlaceholders` treats an empty object as an object schema.

use crate::concerns::json::safe_parse_json;
use crate::defaults::DEFAULT_IMAGE_MIME;
use serde_json::{json, Map, Value};

/// `UNSUPPORTED_SCHEMA_CONSTRAINTS`, in source order.
pub const UNSUPPORTED_SCHEMA_CONSTRAINTS: &[&str] = &[
    "minLength",
    "maxLength",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minItems",
    "maxItems",
    "format",
    "multipleOf",
    "uniqueItems",
    "contains",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contentSchema",
    "prefixItems",
    "additionalItems",
    "default",
    "examples",
    "$schema",
    "$defs",
    "definitions",
    "const",
    "$ref",
    "$comment",
    "deprecated",
    "readOnly",
    "writeOnly",
    "additionalProperties",
    "propertyNames",
    "patternProperties",
    "enumDescriptions",
    "anyOf",
    "oneOf",
    "allOf",
    "not",
    "dependencies",
    "dependentSchemas",
    "dependentRequired",
    "title",
    "optional",
    "~optional",
    "deprecated",
    "if",
    "then",
    "else",
    "contentMediaType",
    "contentEncoding",
    "cornerRadius",
    "fillColor",
    "fontFamily",
    "fontSize",
    "fontWeight",
    "gap",
    "padding",
    "strokeColor",
    "strokeThickness",
    "textColor",
    "errorMessage",
    "errorMessages",
    "x-errorMessage",
    "x-errorMessages",
    "markdownDescription",
    "x-intellij-html-description",
    "x-taplo-info",
    "x-taplo",
    "doNotSuggest",
    "suggestSortText",
    "minProperties",
    "maxProperties",
];

/// `DEFAULT_SAFETY_SETTINGS`.
pub fn default_safety_settings() -> Value {
    json!([
        { "category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "OFF" },
        { "category": "HARM_CATEGORY_DANGEROUS_CONTENT", "threshold": "OFF" },
        { "category": "HARM_CATEGORY_SEXUALLY_EXPLICIT", "threshold": "OFF" },
        { "category": "HARM_CATEGORY_HARASSMENT", "threshold": "OFF" },
        { "category": "HARM_CATEGORY_CIVIC_INTEGRITY", "threshold": "OFF" },
    ])
}

/// `remoteImageMimeType(url)` — extension sniffing on the URL path.
fn remote_image_mime_type(url: &str) -> &'static str {
    let path = match url_pathname_lowercase(url) {
        Some(p) => p,
        None => return DEFAULT_IMAGE_MIME,
    };
    if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        "image/jpeg"
    } else if path.ends_with(".webp") {
        "image/webp"
    } else if path.ends_with(".gif") {
        "image/gif"
    } else if path.ends_with(".bmp") {
        "image/bmp"
    } else {
        DEFAULT_IMAGE_MIME
    }
}

/// `new URL(url).pathname.toLowerCase()`, or `None` when the URL does not parse.
///
/// A *relative* URL fails in JS (`new URL` needs a base), so a bare path yields
/// the default mime — reproduced by requiring a scheme.
fn url_pathname_lowercase(url: &str) -> Option<String> {
    let scheme_end = url.find("://")?;
    if scheme_end == 0 {
        return None;
    }
    let rest = &url[scheme_end + 3..];
    if rest.is_empty() || rest.starts_with('/') {
        return None;
    }
    let after_authority = match rest.find('/') {
        Some(i) => &rest[i..],
        None => "/",
    };
    // Strip query and fragment, which `URL.pathname` excludes.
    let path = after_authority
        .split(['?', '#'])
        .next()
        .unwrap_or(after_authority);
    Some(path.to_lowercase())
}

/// `data:` URL split used by four branches: `(mime, payload)` from
/// `data:<mime>[,;]payload`.
///
/// The source does `url.substring(5, commaIndex).split(";")[0]` without
/// validating `;base64` — reproduced.
fn split_data_url(url: &str) -> Option<(String, String)> {
    let comma = url.find(',')?;
    let mime_part = url.get(5..comma)?;
    let data = &url[comma + 1..];
    let mime = mime_part.split(';').next().unwrap_or("");
    Some((mime.to_string(), data.to_string()))
}

/// `convertOpenAIContentToParts(content)`.
pub fn convert_openai_content_to_parts(content: &Value) -> Vec<Value> {
    let mut parts = Vec::new();

    if let Value::String(s) = content {
        parts.push(json!({"text": s}));
        return parts;
    }

    let Value::Array(items) = content else {
        return parts;
    };

    for item in items {
        match item.get("type").and_then(Value::as_str) {
            Some("text") => {
                parts.push(json!({"text": item.get("text").cloned().unwrap_or(Value::Null)}))
            }
            Some("image_url") => {
                let url = item
                    .get("image_url")
                    .and_then(|i| i.get("url"))
                    .and_then(Value::as_str);
                match url {
                    Some(url) if url.starts_with("data:") => {
                        if let Some((mime, data)) = split_data_url(url) {
                            parts.push(json!({"inlineData": {"mime_type": mime, "data": data}}));
                        }
                    }
                    Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                        parts.push(json!({
                            "fileData": {
                                "fileUri": url,
                                "mimeType": remote_image_mime_type(url),
                            },
                        }));
                    }
                    _ => {}
                }
            }
            Some("input_audio") => {
                if let Some(data) = item
                    .get("input_audio")
                    .and_then(|a| a.get("data"))
                    .filter(|v| js_truthy(v))
                {
                    let format = item
                        .get("input_audio")
                        .and_then(|a| a.get("format"))
                        .filter(|v| js_truthy(v))
                        .map(js_number_core::js_string)
                        .unwrap_or_else(|| "wav".to_string());
                    let mime = if format == "mp3" {
                        "audio/mpeg".to_string()
                    } else {
                        format!("audio/{format}")
                    };
                    parts.push(json!({"inlineData": {"mime_type": mime, "data": data}}));
                }
            }
            Some("audio_url") => {
                let url = item
                    .get("audio_url")
                    .and_then(|a| a.get("url"))
                    .and_then(Value::as_str);
                if let Some(url) = url.filter(|u| u.starts_with("data:")) {
                    if let Some((mime, data)) = split_data_url(url) {
                        parts.push(json!({"inlineData": {"mime_type": mime, "data": data}}));
                    }
                }
            }
            Some("file") => {
                let url = item
                    .get("file")
                    .and_then(|f| f.get("file_data"))
                    .and_then(Value::as_str);
                if let Some(url) = url.filter(|u| u.starts_with("data:")) {
                    if let Some((mime, data)) = split_data_url(url) {
                        parts.push(json!({"inlineData": {"mime_type": mime, "data": data}}));
                    }
                }
            }
            _ => {}
        }
    }

    parts
}

/// `extractTextContent(content, separator = "")`.
pub fn extract_text_content(content: &Value, separator: &str) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
            .map(|c| js_number_core::js_string(c.get("text").unwrap_or(&Value::Null)))
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}

/// `tryParseJSON(str)` — `safeParseJSON(str, null)`.
///
/// Returns `None` for both "not a string" and "parse failed", because the
/// source's fallback is `null` and its callers test `=== null`.
pub fn try_parse_json(input: &Value) -> Option<Value> {
    let parsed = safe_parse_json(input, &Value::Null);
    if parsed.is_null() {
        None
    } else {
        Some(parsed)
    }
}

/// `GEMINI_RESERVED_RESPONSE_KEYS`.
fn reserved_response_key(key: &str) -> Option<&'static str> {
    match key {
        "$ref" => Some("_ref"),
        _ => None,
    }
}

/// `sanitizeFunctionResponsePayload(value)` — renames `$ref` to `_ref` at every
/// level. Objects are rebuilt (key order preserved); arrays map elementwise.
pub fn sanitize_function_response_payload(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(sanitize_function_response_payload)
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, val) in map {
                let renamed = reserved_response_key(key).unwrap_or(key.as_str());
                out.insert(renamed.to_string(), sanitize_function_response_payload(val));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// `sanitizeFunctionResponsePart(part)` — rewrites only `functionResponse.response`.
///
/// A part without an object `response` is returned unchanged (same reference in
/// the source, same value here).
fn sanitize_function_response_part(part: &Value) -> Value {
    let response = part
        .get("functionResponse")
        .and_then(|f| f.get("response"))
        .filter(|v| matches!(v, Value::Object(_)));
    let Some(response) = response else {
        return part.clone();
    };
    let sanitized = sanitize_function_response_payload(response);
    let mut fn_resp = match part.get("functionResponse").and_then(Value::as_object) {
        Some(m) => m.clone(),
        None => return part.clone(),
    };
    fn_resp.insert("response".into(), sanitized);
    let mut out = match part.as_object() {
        Some(m) => m.clone(),
        None => return part.clone(),
    };
    out.insert("functionResponse".into(), Value::Object(fn_resp));
    Value::Object(out)
}

/// `moveFunctionResponsesLast(parts)` — Gemini 4 rejects a merged user turn
/// whose last part is not a `functionResponse`.
fn move_function_responses_last(parts: Vec<Value>) -> Vec<Value> {
    if !parts.iter().any(|p| js_truthy_field(p, "functionResponse")) {
        return parts;
    }
    let (responses, others): (Vec<Value>, Vec<Value>) = parts
        .into_iter()
        .partition(|p| js_truthy_field(p, "functionResponse"));
    others.into_iter().chain(responses).collect()
}

/// `normalizeGeminiContents(contents, isGemini4)`.
///
/// Adjacent same-role turns merge; empty parts and empty turns disappear; the
/// list is forced to start with a user turn; and a trailing model turn gets a
/// synthetic user reply (`Continue.`, or one `functionResponse` per call).
pub fn normalize_gemini_contents(contents: &[Value], is_gemini4: bool) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for c in contents {
        let role = c.get("role").and_then(Value::as_str);
        let Some(Value::Array(parts)) = c.get("parts") else {
            continue;
        };
        if role.is_none() {
            continue;
        }
        let parts: Vec<Value> = parts
            .iter()
            .filter(|p| p.as_object().is_some_and(|m| !m.is_empty()))
            .map(sanitize_function_response_part)
            .collect();
        if parts.is_empty() {
            continue;
        }

        let same_role = out
            .last()
            .and_then(|last| last.get("role").and_then(Value::as_str))
            == role;
        if same_role {
            let last = out.last_mut().expect("checked above");
            let existing = last
                .get_mut("parts")
                .and_then(Value::as_array_mut)
                .expect("array from the source shape");
            existing.extend(parts);
            if is_gemini4 {
                let merged = std::mem::take(existing);
                *existing = move_function_responses_last(merged);
            }
        } else {
            let mut entry = Map::new();
            entry.insert(
                "role".into(),
                Value::String(role.expect("checked").to_string()),
            );
            // `{ ...c, parts }` — any other keys on the turn survive, in order.
            if let Some(map) = c.as_object() {
                for (k, v) in map {
                    if k != "parts" {
                        entry.insert(k.clone(), v.clone());
                    }
                }
            }
            entry.insert("parts".into(), Value::Array(parts));
            out.push(Value::Object(entry));
        }
    }

    if !out.is_empty() && out[0].get("role").and_then(Value::as_str) != Some("user") {
        out.insert(0, json!({"role": "user", "parts": [{"text": "..."}]}));
    }

    if out
        .last()
        .and_then(|l| l.get("role").and_then(Value::as_str))
        == Some("model")
    {
        let last = out.last().expect("checked above");
        let calls: Vec<Value> = last
            .get("parts")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter(|p| js_truthy_field(p, "functionCall"))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        if !calls.is_empty() {
            let responses: Vec<Value> = calls
                .iter()
                .map(|p| {
                    let call = p.get("functionCall").cloned().unwrap_or_else(|| json!({}));
                    let mut fr = Map::new();
                    fr.insert(
                        "name".into(),
                        call.get("name")
                            .filter(|v| js_truthy(v))
                            .cloned()
                            .unwrap_or_else(|| json!("tool")),
                    );
                    fr.insert("response".into(), json!({"result": "Continue."}));
                    if let Some(id) = call.get("id").filter(|v| js_truthy(v)) {
                        // `if (call.id) fr.id = call.id`
                        fr.insert("id".into(), id.clone());
                    }
                    json!({"functionResponse": Value::Object(fr)})
                })
                .collect();
            out.push(json!({"role": "user", "parts": responses}));
        } else {
            out.push(json!({"role": "user", "parts": [{"text": "Continue."}]}));
        }
    }

    out
}

/// `cleanJSONSchemaForAntigravity(schema)` — the six phases, in order.
///
/// A non-object schema is returned untouched.
pub fn clean_json_schema_for_antigravity(schema: &Value) -> Value {
    if !matches!(schema, Value::Object(_)) {
        return schema.clone();
    }
    let mut cleaned = schema.clone();

    convert_const_to_enum(&mut cleaned);
    convert_enum_values_to_strings(&mut cleaned);
    merge_all_of(&mut cleaned);
    convert_prefix_items(&mut cleaned);
    flatten_any_of_one_of(&mut cleaned);
    flatten_type_arrays(&mut cleaned);
    ensure_object_type(&mut cleaned);
    ensure_array_items(&mut cleaned);
    remove_unsupported_keywords(&mut cleaned);
    cleanup_required(&mut cleaned);
    add_placeholders(&mut cleaned);
    enforce_type_constraints(&mut cleaned);

    cleaned
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn js_truthy_field(v: &Value, key: &str) -> bool {
    v.get(key).is_some_and(js_truthy)
}

/// Visit every child value that is a JSON object or array, depth-first.
///
/// The source recurses with `for (const value of Object.values(obj))` and an
/// `if (value && typeof value === "object")` guard, so a string child is skipped
/// while `null` and scalars are not visited.
fn for_each_object_child<F: FnMut(&mut Value)>(obj: &mut Value, mut f: F) {
    match obj {
        Value::Array(items) => {
            for item in items {
                f(item);
            }
        }
        Value::Object(map) => {
            for value in map.values_mut() {
                f(value);
            }
        }
        _ => {}
    }
}

/// The source's `if (!obj || typeof obj !== "object") return;` guard, applied
/// before each phase. Arrays pass that guard and are iterated, so a helper must
/// handle both.
macro_rules! recurse_phase {
    ($name:ident, |$obj:ident| $body:block) => {
        fn $name($obj: &mut Value) {
            if !matches!($obj, Value::Object(_) | Value::Array(_)) {
                return;
            }
            {
                let $obj = &mut *$obj;
                $body
            }
            for_each_object_child($obj, |child| {
                if matches!(child, Value::Object(_) | Value::Array(_)) {
                    $name(child);
                }
            });
        }
    };
}

recurse_phase!(convert_const_to_enum, |obj| {
    if let Value::Object(map) = obj {
        if map.get("const").is_some_and(|v| !v.is_null()) && !map.contains_key("enum") {
            let constant = map.get("const").cloned().unwrap_or(Value::Null);
            map.insert("enum".into(), Value::Array(vec![constant]));
            map.shift_remove("const");
        }
    }
});

recurse_phase!(convert_enum_values_to_strings, |obj| {
    if let Value::Object(map) = obj {
        if let Some(Value::Array(values)) = map.get("enum") {
            let lowered: Vec<Value> = values
                .iter()
                .map(js_number_core::js_string)
                .map(Value::String)
                .collect();
            map.insert("enum".into(), Value::Array(lowered));
            if !map.contains_key("type") {
                map.insert("type".into(), json!("string"));
            }
        }
    }
});

recurse_phase!(merge_all_of, |obj| {
    if let Value::Object(map) = obj {
        if let Some(Value::Array(items)) = map.get("allOf").cloned() {
            let mut merged_properties = Map::new();
            let mut merged_required: Vec<Value> = Vec::new();
            let mut has_properties = false;
            let mut has_required = false;

            for item in &items {
                if let Some(Value::Object(props)) = item.get("properties") {
                    has_properties = true;
                    for (k, v) in props {
                        merged_properties.insert(k.clone(), v.clone());
                    }
                }
                if let Some(Value::Array(req)) = item.get("required") {
                    has_required = true;
                    for r in req {
                        if !merged_required.contains(r) {
                            merged_required.push(r.clone());
                        }
                    }
                }
            }

            map.shift_remove("allOf");
            if has_properties {
                // `{ ...obj.properties, ...merged.properties }` — existing keys
                // keep their position and are overwritten in place.
                let mut props = match map.get("properties") {
                    Some(Value::Object(p)) => p.clone(),
                    _ => Map::new(),
                };
                for (k, v) in merged_properties {
                    props.insert(k, v);
                }
                map.insert("properties".into(), Value::Object(props));
            }
            if has_required {
                let mut required = match map.get("required") {
                    Some(Value::Array(r)) => r.clone(),
                    _ => Vec::new(),
                };
                required.extend(merged_required);
                map.insert("required".into(), Value::Array(required));
            }
        }
    }
});

/// `selectBest(items)` — first index with the highest score.
fn select_best(items: &[Value]) -> usize {
    let mut best_idx = 0usize;
    let mut best_score: i64 = -1;
    for (i, item) in items.iter().enumerate() {
        let score = if item.get("type").and_then(Value::as_str) == Some("object")
            || js_truthy_field(item, "properties")
        {
            3
        } else if item.get("type").and_then(Value::as_str) == Some("array")
            || js_truthy_field(item, "items")
        {
            2
        } else {
            match item.get("type").and_then(Value::as_str) {
                Some(t) if t != "null" => 1,
                _ => 0,
            }
        };
        if score > best_score {
            best_score = score;
            best_idx = i;
        }
    }
    best_idx
}

recurse_phase!(flatten_any_of_one_of, |obj| {
    for key in ["anyOf", "oneOf"] {
        let selected = match obj.get(key).and_then(Value::as_array) {
            Some(items) if !items.is_empty() => {
                let non_null: Vec<Value> = items
                    .iter()
                    .filter(|s| s.get("type").and_then(Value::as_str) != Some("null"))
                    .cloned()
                    .collect();
                if non_null.is_empty() {
                    None
                } else {
                    Some(non_null[select_best(&non_null)].clone())
                }
            }
            _ => None,
        };
        if let Some(selected) = selected {
            if let Value::Object(map) = obj {
                map.shift_remove(key);
                // `Object.assign(obj, selected)` — existing keys keep position.
                if let Value::Object(sel) = selected {
                    for (k, v) in sel {
                        map.insert(k, v);
                    }
                }
            }
        }
    }
});

recurse_phase!(flatten_type_arrays, |obj| {
    let has_properties_before = js_truthy_field(obj, "properties");
    let items_has_shape_before = obj.get("items").is_some_and(|items| {
        items.as_object().is_some_and(|m| !m.is_empty()) && js_truthy_field(items, "type")
    });
    if let Value::Object(map) = obj {
        if let Some(Value::Array(types)) = map.get("type").cloned() {
            let non_null: Vec<Value> = types
                .iter()
                .filter(|t| t.as_str() != Some("null"))
                .cloned()
                .collect();
            let chosen = if non_null.is_empty() {
                json!("string")
            } else if non_null.len() == 1 {
                non_null[0].clone()
            } else {
                let contains = |name: &str| non_null.iter().any(|t| t.as_str() == Some(name));
                if has_properties_before && contains("object") {
                    json!("object")
                } else if items_has_shape_before && contains("array") {
                    json!("array")
                } else if contains("string") {
                    json!("string")
                } else if contains("number") {
                    json!("number")
                } else if contains("integer") {
                    json!("integer")
                } else if contains("boolean") {
                    json!("boolean")
                } else {
                    non_null[0].clone()
                }
            };
            map.insert("type".into(), chosen);
        }
    }
});

/// `ensureObjectType(obj)` — recurses into `properties`' children specially.
fn ensure_object_type(obj: &mut Value) {
    if !matches!(obj, Value::Object(_) | Value::Array(_)) {
        return;
    }
    if let Value::Object(map) = obj {
        if !map.contains_key("type") && map.get("properties").is_some_and(js_truthy) {
            map.insert("type".into(), json!("object"));
        }
    }
    match obj {
        Value::Array(items) => {
            for item in items {
                if matches!(item, Value::Object(_) | Value::Array(_)) {
                    ensure_object_type(item);
                }
            }
        }
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if !matches!(value, Value::Object(_) | Value::Array(_)) {
                    continue;
                }
                if key == "properties" && !value.is_array() {
                    if let Value::Object(props) = value {
                        for sub in props.values_mut() {
                            ensure_object_type(sub);
                        }
                    }
                } else {
                    ensure_object_type(value);
                }
            }
        }
        _ => {}
    }
}

recurse_phase!(convert_prefix_items, |obj| {
    if let Value::Object(map) = obj {
        if let Some(Value::Array(prefix)) = map.get("prefixItems").cloned() {
            if !prefix.is_empty() {
                let variants: Vec<Value> = prefix
                    .into_iter()
                    .filter(|s| s.get("type").and_then(Value::as_str) != Some("null"))
                    .collect();
                if !map.contains_key("items") && variants.len() == 1 {
                    map.insert("items".into(), variants[0].clone());
                } else if !map.contains_key("items") && variants.len() > 1 {
                    map.insert("items".into(), json!({"anyOf": variants}));
                }
                map.shift_remove("prefixItems");
            }
        }
    }
});

/// `ensureArrayItems(obj)` — the shared "items placeholder" rule.
fn fill_missing_items(items: &mut Value) {
    let needs_fill = match items {
        Value::Object(m) => m.is_empty(),
        _ => true,
    };
    if needs_fill {
        *items = json!({"type": "string"});
        return;
    }
    if let Value::Object(m) = items {
        if !m.contains_key("type") {
            let inferred = if js_truthy_field(items, "properties") {
                "object"
            } else if js_truthy_field(items, "items") {
                "array"
            } else {
                "string"
            };
            items
                .as_object_mut()
                .expect("object")
                .insert("type".into(), json!(inferred));
        }
    }
}

recurse_phase!(ensure_array_items, |obj| {
    if let Value::Object(map) = obj {
        if map.get("type").and_then(Value::as_str) == Some("array") {
            let mut items = map.get("items").cloned().unwrap_or(Value::Null);
            let is_object_items = matches!(&items, Value::Object(_));
            if !is_object_items {
                fill_missing_items(&mut items);
            } else {
                // Only an *empty* object triggers the placeholder here; a
                // non-empty one missing `type` is left alone.
                if items.as_object().is_some_and(|m| m.is_empty()) {
                    items = json!({"type": "string"});
                }
            }
            map.insert("items".into(), items);
        }
    }
});

/// `removeUnsupportedKeywords(obj, keywords)` — deletes `x-`-prefixed keys too.
fn remove_unsupported_keywords(obj: &mut Value) {
    match obj {
        Value::Array(items) => {
            for item in items {
                remove_unsupported_keywords(item);
            }
        }
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                if UNSUPPORTED_SCHEMA_CONSTRAINTS.contains(&key.as_str()) || key.starts_with("x-") {
                    map.shift_remove(&key);
                    continue;
                }
                if let Some(value) = map.get_mut(&key) {
                    remove_unsupported_keywords(value);
                }
            }
        }
        _ => {}
    }
}

/// `cleanupRequired(obj)` — drops `required` entries with no matching property.
fn cleanup_required(obj: &mut Value) {
    match obj {
        Value::Array(items) => {
            for item in items {
                cleanup_required(item);
            }
        }
        Value::Object(map) => {
            let valid = match (map.get("required"), map.get("properties")) {
                (Some(Value::Array(required)), Some(Value::Object(properties))) => {
                    let filtered: Vec<Value> = required
                        .iter()
                        .filter(|field| field.as_str().is_some_and(|f| properties.contains_key(f)))
                        .cloned()
                        .collect();
                    Some(filtered)
                }
                _ => None,
            };
            if let Some(valid) = valid {
                if valid.is_empty() {
                    map.shift_remove("required");
                } else {
                    map.insert("required".into(), Value::Array(valid));
                }
            }
            for value in map.values_mut() {
                if matches!(value, Value::Object(_) | Value::Array(_)) {
                    cleanup_required(value);
                }
            }
        }
        _ => {}
    }
}

/// One placeholder schema the source injects.
fn placeholder_schema() -> Value {
    json!({
        "reason": {
            "type": "string",
            "description": "Brief explanation of why you are calling this tool",
        },
    })
}

/// `addPlaceholders(obj)`.
fn add_placeholders(obj: &mut Value) {
    match obj {
        Value::Array(items) => {
            for item in items {
                add_placeholders(item);
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                map.insert("type".into(), json!("object"));
                map.insert("properties".into(), placeholder_schema());
                map.insert("required".into(), json!(["reason"]));
                return;
            }
            if map.get("type").and_then(Value::as_str) == Some("object") {
                let empty_properties = match map.get("properties") {
                    Some(Value::Object(p)) => p.is_empty(),
                    _ => true,
                };
                if empty_properties {
                    map.insert("properties".into(), placeholder_schema());
                    map.insert("required".into(), json!(["reason"]));
                }
            }
            for value in map.values_mut() {
                if matches!(value, Value::Object(_) | Value::Array(_)) {
                    add_placeholders(value);
                }
            }
        }
        _ => {}
    }
}

/// `enforceTypeConstraints(obj)` — recurses **first**, then strips, exactly as
/// the source does (so a child is cleaned with the parent's old shape).
fn enforce_type_constraints(obj: &mut Value) {
    if !matches!(obj, Value::Object(_) | Value::Array(_)) {
        return;
    }
    for_each_object_child(obj, |child| {
        if matches!(child, Value::Object(_) | Value::Array(_)) {
            enforce_type_constraints(child);
        }
    });

    let Value::Object(map) = obj else {
        return;
    };
    if map.get("type").and_then(Value::as_str) == Some("array") {
        map.shift_remove("properties");
        map.shift_remove("required");
        let mut items = map.get("items").cloned().unwrap_or(Value::Null);
        let is_object_items = matches!(&items, Value::Object(_));
        let empty_object = items.as_object().is_some_and(|m| m.is_empty());
        if !is_object_items || empty_object {
            items = json!({"type": "string"});
        } else if !items.as_object().is_some_and(|m| m.contains_key("type")) {
            let inferred = if js_truthy_field(&items, "properties") {
                "object"
            } else if js_truthy_field(&items, "items") {
                "array"
            } else {
                "string"
            };
            items
                .as_object_mut()
                .expect("object")
                .insert("type".into(), json!(inferred));
        }
        map.insert("items".into(), items);
    } else {
        map.shift_remove("items");
    }

    if map.get("type").and_then(Value::as_str) != Some("object") {
        map.shift_remove("properties");
        map.shift_remove("required");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_to_parts_covers_every_block_kind() {
        assert_eq!(
            convert_openai_content_to_parts(&json!("hi")),
            vec![json!({"text": "hi"})]
        );
        assert_eq!(
            convert_openai_content_to_parts(&json!([
                {"type": "text", "text": "a"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
                {"type": "image_url", "image_url": {"url": "https://x/y.JPG?q=1"}},
                {"type": "input_audio", "input_audio": {"data": "AAA", "format": "mp3"}},
                {"type": "file", "file": {"file_data": "data:application/pdf;base64,QQ=="}},
                {"type": "unknown"},
            ])),
            vec![
                json!({"text": "a"}),
                json!({"inlineData": {"mime_type": "image/png", "data": "QUJD"}}),
                json!({"fileData": {"fileUri": "https://x/y.JPG?q=1", "mimeType": "image/jpeg"}}),
                json!({"inlineData": {"mime_type": "audio/mpeg", "data": "AAA"}}),
                json!({"inlineData": {"mime_type": "application/pdf", "data": "QQ=="}}),
            ]
        );
    }

    #[test]
    fn text_extraction_joins_with_the_given_separator() {
        let content = json!([{"type": "text", "text": "a"}, {"type": "image_url"}, {"type": "text", "text": "b"}]);
        assert_eq!(extract_text_content(&content, ""), "ab");
        assert_eq!(extract_text_content(&content, "\n"), "a\nb");
        assert_eq!(extract_text_content(&json!(5), ""), "");
    }

    #[test]
    fn schema_cleaning_matches_the_source_phases() {
        // `const` becomes a string enum and the object type is inferred. The
        // placeholder is NOT injected here: `properties` is non-empty, and the
        // source's `addPlaceholders` only fills an empty `properties` object.
        assert_eq!(
            clean_json_schema_for_antigravity(&json!({
                "properties": {"mode": {"const": 1}},
            })),
            json!({
                "properties": {"mode": {"enum": ["1"], "type": "string"}},
                "type": "object",
            })
        );
    }

    #[test]
    fn schema_cleaning_flattens_compositions() {
        let cleaned = clean_json_schema_for_antigravity(&json!({
            "type": "object",
            "properties": {
                "a": {"anyOf": [{"type": "null"}, {"type": "object", "properties": {"x": {"type": "string"}}}]},
                "b": {"type": ["null", "string"]},
                "c": {"allOf": [{"properties": {"y": {"type": "number"}}}, {"required": ["y"]}]},
            },
        }));
        assert_eq!(cleaned["properties"]["a"]["type"], json!("object"));
        assert_eq!(cleaned["properties"]["b"]["type"], json!("string"));
        assert_eq!(
            cleaned["properties"]["c"]["properties"]["y"],
            json!({"type": "number"})
        );
        assert_eq!(cleaned["properties"]["c"]["required"], json!(["y"]));
    }

    #[test]
    fn empty_object_schema_gets_the_reason_placeholder() {
        let cleaned = clean_json_schema_for_antigravity(&json!({}));
        assert_eq!(cleaned["type"], json!("object"));
        assert_eq!(cleaned["required"], json!(["reason"]));
        assert_eq!(cleaned["properties"]["reason"]["type"], json!("string"));
    }

    #[test]
    fn non_object_schema_is_untouched() {
        assert_eq!(clean_json_schema_for_antigravity(&json!("x")), json!("x"));
        assert_eq!(clean_json_schema_for_antigravity(&json!(null)), json!(null));
    }

    #[test]
    fn normalize_merges_turns_and_forces_user_boundaries() {
        let out = normalize_gemini_contents(
            &[
                json!({"role": "model", "parts": [{"text": "a"}]}),
                json!({"role": "user", "parts": [{"text": "b"}]}),
                json!({"role": "user", "parts": [{"text": "c"}, {}]}),
            ],
            false,
        );
        assert_eq!(
            out,
            vec![
                json!({"role": "user", "parts": [{"text": "..."}]}),
                json!({"role": "model", "parts": [{"text": "a"}]}),
                json!({"role": "user", "parts": [{"text": "b"}, {"text": "c"}]}),
            ]
        );
    }

    #[test]
    fn trailing_model_turn_gets_synthetic_replies() {
        let with_call = normalize_gemini_contents(
            &[
                json!({"role": "user", "parts": [{"text": "hi"}]}),
                json!({"role": "model", "parts": [{"functionCall": {"id": "t1", "name": "f"}}]}),
            ],
            false,
        );
        assert_eq!(
            with_call.last().expect("appended"),
            &json!({"role": "user", "parts": [{"functionResponse": {"name": "f", "response": {"result": "Continue."}, "id": "t1"}}]})
        );

        let plain = normalize_gemini_contents(
            &[
                json!({"role": "user", "parts": [{"text": "hi"}]}),
                json!({"role": "model", "parts": [{"text": "x"}]}),
            ],
            false,
        );
        assert_eq!(
            plain.last().expect("appended"),
            &json!({"role": "user", "parts": [{"text": "Continue."}]})
        );
    }

    #[test]
    fn gemini4_moves_function_responses_last_after_merging() {
        let out = normalize_gemini_contents(
            &[
                json!({"role": "user", "parts": [{"text": "hi"}]}),
                json!({"role": "user", "parts": [{"functionResponse": {"name": "f", "response": {}}}, {"text": "tail"}]}),
            ],
            true,
        );
        assert_eq!(
            out[0],
            json!({"role": "user", "parts": [{"text": "hi"}, {"text": "tail"}, {"functionResponse": {"name": "f", "response": {}}}]})
        );
    }

    #[test]
    fn reserved_ref_is_renamed_at_every_level() {
        assert_eq!(
            sanitize_function_response_payload(
                &json!({"$ref": "#/a", "nested": [{"$ref": 1}], "keep": 2})
            ),
            json!({"_ref": "#/a", "nested": [{"_ref": 1}], "keep": 2})
        );
    }
}
