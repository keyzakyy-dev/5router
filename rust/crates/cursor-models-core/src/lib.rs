//! Port of the pure parsers in `open-sse/services/cursorModels.js`,
//! `open-sse/services/commandcodeModels.js`, and the decode half of
//! `open-sse/utils/cursorProtobuf.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `parseCursorUsableModels(payload)` | [`parse_cursor_usable_models`] |
//! | `parseCursorAvailableModels(payload)` | [`parse_cursor_available_models`] |
//! | `mergeCursorModelFlags(models, payload)` | [`merge_cursor_model_flags`] |
//! | `resolveAutoModelSelection(models)` | [`resolve_auto_model_selection`] |
//! | `parseCommandCodeModels(data)` | [`parse_command_code_models`] |
//!
//! **Not ported:** `resolveCursorModels` / `resolveKiroModels` /
//! `resolveCommandCodeModels` (network + cache) and `cursorProtobuf`'s `encode*`
//! family (Cursor chat is transport-bound).

pub mod protobuf;
pub mod protobuf_decode;
pub mod protobuf_encode;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use protobuf::{decode_message, first_record, records, FieldValue};

// agent.v1.ModelDetails field numbers.
const MODEL_ID_FIELD: u32 = 1;
const DISPLAY_MODEL_ID_FIELD: u32 = 3;
const DISPLAY_NAME_FIELD: u32 = 4;
const DISPLAY_NAME_SHORT_FIELD: u32 = 5;
const RESPONSE_MODELS_FIELD: u32 = 1;

// agent.v1.AvailableModels (response field 2).
const RESPONSE_AVAILABLE_MODELS_FIELD: u32 = 2;
const AVAILABLE_MODEL_NAME_FIELD: u32 = 1;
const AVAILABLE_MODEL_DEFAULT_ON_FIELD: u32 = 2;
const AVAILABLE_MODEL_IS_CHAT_ONLY_FIELD: u32 = 4;
const AVAILABLE_MODEL_SUPPORTS_AGENT_FIELD: u32 = 5;
const AVAILABLE_MODEL_IS_HIDDEN_FIELD: u32 = 35;

/// `COMMANDCODE_MODELS_URL`.
pub const COMMANDCODE_MODELS_URL: &str =
    "https://api.commandcode.ai/provider/v1/models?view=client";

/// `PROVIDER_OAUTH.cursor.agentEndpoint` (`providers/registry/cursor.js`).
pub const CURSOR_AGENT_ENDPOINT: &str = "https://agent.api5.cursor.sh";

/// `PROVIDER_OAUTH.cursor.modelsEndpoint`.
pub const CURSOR_MODELS_ENDPOINT: &str = "/agent.v1.AgentService/GetUsableModels";

/// `getCursorModelsUrl()`.
///
/// Returns `None` when either endpoint is missing (the source returns `null`
/// then). A trailing `/` on the agent endpoint is dropped before concatenation.
pub fn cursor_models_url() -> Option<String> {
    let agent = CURSOR_AGENT_ENDPOINT.trim_end_matches('/');
    let models = CURSOR_MODELS_ENDPOINT;
    if agent.is_empty() || models.is_empty() {
        return None;
    }
    Some(format!("{agent}{models}"))
}

/// `cacheKey(credentials)`.
///
/// Seed is `machineId:accessToken` with falsy parts dropped; an empty seed is
/// the literal `"cursor-anonymous"`. A truthy non-string part is `String`-ed.
pub fn cache_key(credentials: Option<&Value>) -> String {
    let machine_id = credentials
        .and_then(|c| c.get("providerSpecificData"))
        .and_then(|psd| psd.get("machineId"))
        .filter(|value| js_truthy(value));
    let access_token = credentials
        .and_then(|c| c.get("accessToken"))
        .filter(|value| js_truthy(value));
    let seed = [machine_id, access_token]
        .into_iter()
        .flatten()
        .map(js_seed_string)
        .collect::<Vec<_>>()
        .join(":");
    if seed.is_empty() {
        return "cursor-anonymous".to_string();
    }
    let mut hasher = Sha256::new();
    hasher.update(format!("cursor:{seed}").as_bytes());
    hex::encode(hasher.finalize())
}

/// `String(value)` for a truthy scalar; arrays stringify as `[object Object]`
/// here because the source only ever sees strings and numbers in practice.
fn js_seed_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_number_core::js_number_to_string(n),
        Value::Bool(b) => b.to_string(),
        Value::Array(_) | Value::Object(_) => "[object Object]".to_string(),
        Value::Null => "null".to_string(),
    }
}

/// `firstString(fields, fieldNumber)`.
///
/// `if (!value || typeof value === "number") return ""` — a VARINT record is a
/// number in JS and therefore never a string here.
fn first_string(fields: &[(u32, Vec<FieldValue>)], field_number: u32) -> String {
    let Some(record) = first_record(fields, field_number) else {
        return String::new();
    };
    match record.bytes() {
        Some(bytes) if !bytes.is_empty() => String::from_utf8_lossy(bytes).to_string(),
        _ => String::new(),
    }
}

/// `firstBool(fields, fieldNumber)` — `value === 1`, a **strict** comparison.
fn first_bool(fields: &[(u32, Vec<FieldValue>)], field_number: u32) -> bool {
    first_record(fields, field_number).and_then(FieldValue::as_u64) == Some(1)
}

/// `typeof value === "number"` for a LEN record is never true in the source
/// (a slice is an object), so only VARINT records are skipped.
fn usable_entry(record: &FieldValue) -> Option<&[u8]> {
    if record.is_varint {
        return None;
    }
    match record.bytes() {
        Some(bytes) if !bytes.is_empty() => Some(bytes),
        _ => None,
    }
}

/// `parseCursorUsableModels(payload)`.
///
/// Returns `[{id, name}]` in payload order, deduped by id. The name falls back
/// through display name, short display name, display model id, then the id
/// itself, and is trimmed.
pub fn parse_cursor_usable_models(payload: &[u8]) -> Vec<Value> {
    let response = decode_message(payload);
    let mut seen: Vec<String> = Vec::new();
    let mut models: Vec<Value> = Vec::new();

    for entry in records(&response, RESPONSE_MODELS_FIELD) {
        let Some(bytes) = usable_entry(entry) else {
            continue;
        };
        let detail = decode_message(bytes);
        let id = first_string(&detail, MODEL_ID_FIELD).trim().to_string();
        if id.is_empty() || seen.contains(&id) {
            continue;
        }
        seen.push(id.clone());

        let name = first_string(&detail, DISPLAY_NAME_FIELD);
        let name = if !name.is_empty() {
            name
        } else {
            let short = first_string(&detail, DISPLAY_NAME_SHORT_FIELD);
            if !short.is_empty() {
                short
            } else {
                let display_id = first_string(&detail, DISPLAY_MODEL_ID_FIELD);
                if !display_id.is_empty() {
                    display_id
                } else {
                    id.clone()
                }
            }
        };
        models.push(json!({"id": id, "name": name.trim()}));
    }

    models
}

/// `parseCursorAvailableModels(payload)`.
///
/// Returns the picker flags; `supportsAgent`, `defaultOn`, `isChatOnly` and
/// `isHidden` are all strict `=== 1` tests, so an absent field is `false`.
pub fn parse_cursor_available_models(payload: &[u8]) -> Vec<Value> {
    let response = decode_message(payload);
    let mut seen: Vec<String> = Vec::new();
    let mut models: Vec<Value> = Vec::new();

    for entry in records(&response, RESPONSE_AVAILABLE_MODELS_FIELD) {
        let Some(bytes) = usable_entry(entry) else {
            continue;
        };
        let fields = decode_message(bytes);
        let id = first_string(&fields, AVAILABLE_MODEL_NAME_FIELD)
            .trim()
            .to_string();
        if id.is_empty() || seen.contains(&id) {
            continue;
        }
        seen.push(id.clone());

        models.push(json!({
            "id": id,
            "defaultOn": first_bool(&fields, AVAILABLE_MODEL_DEFAULT_ON_FIELD),
            "isChatOnly": first_bool(&fields, AVAILABLE_MODEL_IS_CHAT_ONLY_FIELD),
            "supportsAgent": first_bool(&fields, AVAILABLE_MODEL_SUPPORTS_AGENT_FIELD),
            "isHidden": first_bool(&fields, AVAILABLE_MODEL_IS_HIDDEN_FIELD),
        }));
    }

    models
}

/// `mergeCursorModelFlags(models, payload)`.
///
/// Returns `models` **unchanged** (the same values) when the payload carries no
/// available-models field or `models` is not an array; otherwise each model
/// whose id matches gets the flags spread over it (the flags win on a collision,
/// which matches `{...model, ...flags}`).
pub fn merge_cursor_model_flags(models: Option<&Value>, payload: &[u8]) -> Value {
    let available = parse_cursor_available_models(payload);
    let Some(Value::Array(items)) = models else {
        return models.cloned().unwrap_or(Value::Null);
    };
    if available.is_empty() {
        return Value::Array(items.clone());
    }

    let merged: Vec<Value> = items
        .iter()
        .map(|model| {
            let Some(id) = model.get("id").and_then(Value::as_str) else {
                return model.clone();
            };
            let flags = available
                .iter()
                .find(|candidate| candidate.get("id").and_then(Value::as_str) == Some(id));
            match flags {
                Some(flags) => {
                    let mut combined = match model {
                        Value::Object(map) => map.clone(),
                        _ => Map::new(),
                    };
                    if let Value::Object(flags) = flags {
                        for (key, value) in flags {
                            combined.insert(key.clone(), value.clone());
                        }
                    }
                    Value::Object(combined)
                }
                None => model.clone(),
            }
        })
        .collect();
    Value::Array(merged)
}

/// `resolveAutoModelSelection(models)`.
///
/// `None` is the source's `null`. The usable set requires
/// `supportsAgent && !isChatOnly && !isHidden`; `defaultOn` breaks the tie, and
/// the first usable model wins otherwise.
pub fn resolve_auto_model_selection(models: Option<&Value>) -> Option<Value> {
    let items = match models {
        Some(Value::Array(items)) if !items.is_empty() => items,
        _ => return None,
    };
    let usable: Vec<&Value> = items
        .iter()
        .filter(|model| {
            model.get("supportsAgent").and_then(Value::as_bool) == Some(true)
                && model.get("isChatOnly").and_then(Value::as_bool) != Some(true)
                && model.get("isHidden").and_then(Value::as_bool) != Some(true)
        })
        .collect();
    if usable.is_empty() {
        return None;
    }
    let preferred = usable
        .iter()
        .find(|model| model.get("defaultOn").and_then(Value::as_bool) == Some(true))
        .copied()
        .unwrap_or(usable[0]);
    Some(json!({
        "modelId": preferred.get("id").cloned().unwrap_or(Value::Null),
        "matchedBy": "auto-default",
    }))
}

/// `parseCommandCodeModels(data)`.
///
/// Rows without an `id` and rows marked `hidden` are dropped. `description`
/// falls back to `null` (not omitted), and `maxOutputTokens` is **omitted** when
/// absent — that is a different shape from `description`.
pub fn parse_command_code_models(data: &Value) -> Vec<Value> {
    let models = data
        .get("data")
        .filter(|value| value.is_array())
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    models
        .iter()
        .filter(|model| {
            model.get("id").is_some_and(js_truthy) && !model.get("hidden").is_some_and(js_truthy)
        })
        .map(|model| {
            let id = model.get("id").cloned().unwrap_or(Value::Null);
            let modalities: Vec<Value> = model
                .get("inputModalities")
                .filter(|value| value.is_array())
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let efforts: Vec<Value> = model
                .get("reasoningEfforts")
                .filter(|value| value.is_array())
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            // `model.display?.label || model.name || model.id`
            let name = model
                .get("display")
                .and_then(|display| display.get("label"))
                .filter(|value| js_truthy(value))
                .or_else(|| model.get("name").filter(|value| js_truthy(value)))
                .cloned()
                .unwrap_or_else(|| id.clone());
            // `model.display?.description || null`
            let description = model
                .get("display")
                .and_then(|display| display.get("description"))
                .filter(|value| js_truthy(value))
                .cloned()
                .unwrap_or(Value::Null);

            let mut out = Map::new();
            out.insert("id".into(), id);
            out.insert("name".into(), name);
            out.insert("description".into(), description);
            // `contextLength: model.context_length` — an absent key reads as
            // `undefined`, which `JSON.stringify` drops; a present `null` stays
            // `null`. The two shapes are not interchangeable on the wire.
            if let Some(value) = model.get("context_length") {
                out.insert("contextLength".into(), value.clone());
            }
            // `model.maxOutputTokens ?? undefined` — the key is absent, not null.
            if let Some(value) = model.get("maxOutputTokens").filter(|v| !v.is_null()) {
                out.insert("maxOutputTokens".into(), value.clone());
            }
            out.insert(
                "isVL".into(),
                json!(modalities.iter().any(|m| m.as_str() == Some("image"))),
            );
            out.insert("isReasoning".into(), json!(!efforts.is_empty()));
            Value::Object(out)
        })
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a LEN field whose payload is `bytes`.
    fn len_field(field: u32, bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![((field << 3) | 2) as u8];
        let mut length = bytes.len();
        while length >= 0x80 {
            out.push(((length & 0x7f) as u8) | 0x80);
            length >>= 7;
        }
        out.push(length as u8);
        out.extend_from_slice(bytes);
        out
    }

    fn varint_field(field: u32, value: u64) -> Vec<u8> {
        let mut out = vec![(field << 3) as u8];
        let mut remaining = value;
        while remaining >= 0x80 {
            out.push(((remaining & 0x7f) as u8) | 0x80);
            remaining >>= 7;
        }
        out.push(remaining as u8);
        out
    }

    #[test]
    fn usable_models_decode_in_payload_order_with_name_fallbacks() {
        let full = len_field(MODEL_ID_FIELD, b"m1");
        let mut detail = full;
        detail.extend(len_field(DISPLAY_NAME_FIELD, b"Display One"));
        let payload = len_field(RESPONSE_MODELS_FIELD, &detail);
        let models = parse_cursor_usable_models(&payload);
        assert_eq!(models[0]["id"], json!("m1"));
        assert_eq!(models[0]["name"], json!("Display One"));
    }

    #[test]
    fn a_usable_model_falls_back_to_its_id_for_the_name() {
        let detail = len_field(MODEL_ID_FIELD, b"only-id");
        let payload = len_field(RESPONSE_MODELS_FIELD, &detail);
        let models = parse_cursor_usable_models(&payload);
        assert_eq!(models[0]["name"], json!("only-id"));
    }

    #[test]
    fn duplicate_ids_are_dropped() {
        let detail = len_field(MODEL_ID_FIELD, b"m1");
        let mut payload = len_field(RESPONSE_MODELS_FIELD, &detail);
        payload.extend(len_field(RESPONSE_MODELS_FIELD, &detail));
        assert_eq!(parse_cursor_usable_models(&payload).len(), 1);
    }

    #[test]
    fn an_empty_payload_yields_no_models() {
        assert!(parse_cursor_usable_models(&[]).is_empty());
        assert!(parse_cursor_available_models(&[]).is_empty());
    }

    #[test]
    fn available_models_decode_strict_boolean_flags() {
        let mut detail = len_field(AVAILABLE_MODEL_NAME_FIELD, b"m1");
        detail.extend(varint_field(AVAILABLE_MODEL_DEFAULT_ON_FIELD, 1));
        detail.extend(varint_field(AVAILABLE_MODEL_SUPPORTS_AGENT_FIELD, 1));
        // Any value other than 1 is false.
        detail.extend(varint_field(AVAILABLE_MODEL_IS_HIDDEN_FIELD, 2));
        let payload = len_field(RESPONSE_AVAILABLE_MODELS_FIELD, &detail);
        let models = parse_cursor_available_models(&payload);
        assert_eq!(models[0]["id"], json!("m1"));
        assert_eq!(models[0]["defaultOn"], json!(true));
        assert_eq!(models[0]["supportsAgent"], json!(true));
        assert_eq!(
            models[0]["isChatOnly"],
            json!(false),
            "absent field is false"
        );
        assert_eq!(models[0]["isHidden"], json!(false), "2 is not 1");
    }

    #[test]
    fn merging_flags_keeps_models_untouched_when_the_payload_has_none() {
        let models = json!([{"id": "m1", "name": "One"}]);
        let merged = merge_cursor_model_flags(Some(&models), &[]);
        assert_eq!(merged, models);
    }

    #[test]
    fn merging_spreads_matching_flags_and_leaves_others_alone() {
        let mut detail = len_field(AVAILABLE_MODEL_NAME_FIELD, b"m1");
        detail.extend(varint_field(AVAILABLE_MODEL_SUPPORTS_AGENT_FIELD, 1));
        let payload = len_field(RESPONSE_AVAILABLE_MODELS_FIELD, &detail);
        let models = json!([
            {"id": "m1", "name": "One"},
            {"id": "m2", "name": "Two"},
        ]);
        let merged = merge_cursor_model_flags(Some(&models), &payload);
        assert_eq!(merged[0]["supportsAgent"], json!(true));
        assert_eq!(merged[0]["name"], json!("One"), "existing keys survive");
        assert_eq!(
            merged[1],
            json!({"id": "m2", "name": "Two"}),
            "unmatched kept"
        );
    }

    #[test]
    fn merging_a_non_array_returns_it_unchanged() {
        assert_eq!(merge_cursor_model_flags(None, &[]), Value::Null);
        let string = json!("x");
        assert_eq!(merge_cursor_model_flags(Some(&string), &[]), string);
    }

    #[test]
    fn auto_selection_prefers_the_default_on_usable_model() {
        let models = json!([
            {"id": "hidden", "supportsAgent": true, "isHidden": true},
            {"id": "chat", "supportsAgent": true, "isChatOnly": true},
            {"id": "a", "supportsAgent": true},
            {"id": "b", "supportsAgent": true, "defaultOn": true},
        ]);
        let picked = resolve_auto_model_selection(Some(&models)).expect("a model");
        assert_eq!(picked["modelId"], json!("b"));
        assert_eq!(picked["matchedBy"], json!("auto-default"));
    }

    #[test]
    fn auto_selection_falls_back_to_the_first_usable_model() {
        let models = json!([
            {"id": "a", "supportsAgent": true},
            {"id": "b", "supportsAgent": true},
        ]);
        assert_eq!(
            resolve_auto_model_selection(Some(&models)).unwrap()["modelId"],
            json!("a")
        );
    }

    #[test]
    fn auto_selection_is_null_without_a_usable_model() {
        assert!(resolve_auto_model_selection(None).is_none());
        assert!(resolve_auto_model_selection(Some(&json!([]))).is_none());
        let none_usable = json!([{"id": "a", "isHidden": true}]);
        assert!(resolve_auto_model_selection(Some(&none_usable)).is_none());
    }

    #[test]
    fn commandcode_rows_drop_hidden_and_id_less_entries() {
        let data = json!({"data": [
            {"id": "a", "name": "A", "inputModalities": ["image"], "reasoningEfforts": ["high"]},
            {"id": "b", "hidden": true},
            {"name": "no-id"},
            {"id": "c", "display": {"label": "Label", "description": "Desc"}, "context_length": 100000},
        ]});
        let models = parse_command_code_models(&data);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["isVL"], json!(true));
        assert_eq!(models[0]["isReasoning"], json!(true));
        assert_eq!(models[1]["name"], json!("Label"));
        assert_eq!(models[1]["description"], json!("Desc"));
        assert_eq!(models[1]["contextLength"], json!(100000));
        // `maxOutputTokens ?? undefined` — the key is absent.
        assert!(models[1].get("maxOutputTokens").is_none());
        assert_eq!(
            models[0]["description"],
            json!(Value::Null),
            "null, not absent"
        );
    }

    #[test]
    fn commandcode_without_a_data_array_is_empty() {
        assert!(parse_command_code_models(&json!({})).is_empty());
        assert!(parse_command_code_models(&json!({"data": "x"})).is_empty());
        assert!(parse_command_code_models(&json!({"data": []})).is_empty());
    }

    #[test]
    fn the_models_url_joins_the_agent_endpoint_and_path() {
        assert_eq!(
            cursor_models_url().unwrap(),
            "https://agent.api5.cursor.sh/agent.v1.AgentService/GetUsableModels"
        );
    }

    // Expected keys measured from the source module itself.
    #[test]
    fn cache_key_hashes_the_machine_id_and_access_token() {
        let key = |value: Value| cache_key(Some(&value));
        assert_eq!(
            key(json!({"providerSpecificData": {"machineId": "m"}, "accessToken": "a"})),
            "19ae84db32008b6789301ea1aa4b706142708dc97577681d7a9991d28033dbbe"
        );
        assert_eq!(
            key(json!({"providerSpecificData": {"machineId": "m"}})),
            "d9dd7cb4383d1a35a6d6b490380625da2136af7dd0eb2faa626667f6647690a4"
        );
        assert_eq!(
            key(json!({"accessToken": "a"})),
            "a271314b2f911bdcd7f7b559ac82f981d331310216d7e356ee94611be6937d62"
        );
        // A number is `String`-ed, and a refresh token is not part of the seed.
        assert_eq!(
            key(json!({"providerSpecificData": {"machineId": 7}, "accessToken": "a"})),
            "b387ef94f32475bb667ff30ce8e810b893a371fba71a03a70c0db9fc8402a3ce"
        );
        let with_refresh = json!({
            "providerSpecificData": {"machineId": "m"}, "accessToken": "a", "refreshToken": "r"
        });
        assert_eq!(
            cache_key(Some(&with_refresh)),
            "19ae84db32008b6789301ea1aa4b706142708dc97577681d7a9991d28033dbbe"
        );
    }

    #[test]
    fn an_empty_cursor_credential_is_anonymous() {
        assert_eq!(cache_key(None), "cursor-anonymous");
        assert_eq!(cache_key(Some(&json!({}))), "cursor-anonymous");
        assert_eq!(
            cache_key(Some(
                &json!({"providerSpecificData": {"machineId": ""}, "accessToken": ""})
            )),
            "cursor-anonymous"
        );
    }
}
