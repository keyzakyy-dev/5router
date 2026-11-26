//! Port of `open-sse/translator/concerns/*` — translator helpers with logic.
//!
//! Kept apart from the crate root's enum re-exports: `concerns` functions take
//! and return `serde_json::Value`, while everything at the root is a `&str`
//! constant.

pub mod chunk;
pub mod gemini_format;
pub mod image;
pub mod image_fetch;
pub mod json;
pub mod kiro_constants;
pub mod kiro_conversation;
pub mod max_tokens;
pub mod message;
pub mod modality;
pub mod param_support;
pub mod reasoning;
pub mod thinking;
pub mod thinking_unified;

use serde_json::Value;

/// JS truthiness, shared by the `||`/`&&` conditions these translators copy
/// verbatim from the source.
pub(crate) fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}
