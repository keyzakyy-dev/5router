//! Port of `open-sse/translator/concerns/chunk.js`.
//!
//! `buildChunk` assembles the OpenAI `chat.completion.chunk` envelope. The
//! caller supplies `id`/`created`/`model` so each translator keeps its own
//! id-generation and `created` semantics — nothing here reads the clock.
//!
//! Key order is part of the output: the JSON is serialised and compared as text
//! in the crosscheck, so `id, object, created, model, choices` and
//! `index, delta, finish_reason` must stay in this order.

use serde_json::{Map, Value};

/// The `id`/`created`/`model` a chunk carries. `created` is a JSON number the
/// caller already chose (`Date.now()/1000` in JS); it is passed through as-is so
/// `0` and large values keep their exact form.
pub struct ChunkMeta<'a> {
    pub id: &'a Value,
    pub created: &'a Value,
    pub model: &'a Value,
}

/// `buildChunk({ id, created, model }, delta, finishReason = null)`.
///
/// `finish_reason` is `null` when the caller passes `undefined`, matching the
/// JS default parameter.
pub fn build_chunk(meta: ChunkMeta<'_>, delta: &Value, finish_reason: Option<&Value>) -> Value {
    let mut choice = Map::new();
    choice.insert("index".into(), Value::from(0));
    choice.insert("delta".into(), delta.clone());
    choice.insert(
        "finish_reason".into(),
        finish_reason.cloned().unwrap_or(Value::Null),
    );

    let mut obj = Map::new();
    obj.insert("id".into(), meta.id.clone());
    obj.insert(
        "object".into(),
        Value::String("chat.completion.chunk".into()),
    );
    obj.insert("created".into(), meta.created.clone());
    obj.insert("model".into(), meta.model.clone());
    obj.insert("choices".into(), Value::Array(vec![Value::Object(choice)]));
    Value::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta<'a>(id: &'a Value, created: &'a Value, model: &'a Value) -> ChunkMeta<'a> {
        ChunkMeta { id, created, model }
    }

    #[test]
    fn assembles_the_envelope_in_source_key_order() {
        let (id, created, model) = (json!("chatcmpl-1"), json!(1795000000), json!("gpt-4o"));
        let got = build_chunk(
            meta(&id, &created, &model),
            &json!({"role": "assistant"}),
            None,
        );
        // Key order is the contract: serialise and compare as text.
        assert_eq!(
            serde_json::to_string(&got).unwrap(),
            r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","created":1795000000,"model":"gpt-4o","choices":[{"index":0,"delta":{"role":"assistant"},"finish_reason":null}]}"#
        );
    }

    #[test]
    fn carries_a_finish_reason_when_given_one() {
        let (id, created, model) = (json!("a"), json!(0), json!("m"));
        let got = build_chunk(
            meta(&id, &created, &model),
            &json!({}),
            Some(&json!("stop")),
        );
        assert_eq!(got["choices"][0]["finish_reason"], json!("stop"));
    }

    #[test]
    fn empty_delta_is_kept_as_an_empty_object() {
        let (id, created, model) = (json!("a"), json!(0), json!("m"));
        let got = build_chunk(meta(&id, &created, &model), &json!({}), None);
        assert_eq!(got["choices"][0]["delta"], json!({}));
        assert!(got["choices"][0]["delta"].as_object().unwrap().is_empty());
    }
}
