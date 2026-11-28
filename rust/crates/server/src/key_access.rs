//! `src/sse/services/keyAccess.js` — the per-API-key access engine (the DB half;
//! the pure helpers are in `key-access-core`).
//!
//! Two modes per key: unrestricted (no key, unknown key, or `access.restricted`
//! false) or restricted, where only the combos and models in the allow list may
//! be called. Matching is exact and case-insensitive on **resolved** identities,
//! so every spelling that routes to the same target is treated the same.
//!
//! # Security notes
//!
//! * The key is read from the same four places the dashboard guard reads it
//!   (`Authorization: Bearer`, `x-api-key`, `x-goog-api-key`, `?key=`). Reading
//!   fewer would let a restricted key sent as `x-goog-api-key` look like "no
//!   key" — i.e. unrestricted.
//! * The check runs before any credential lookup, so a denied request never
//!   touches a provider account.
//! * Fail-closed: a key that cannot be resolved to a record is treated as
//!   unrestricted *only* because it never passed `requireApiKey` as a real key;
//!   when `requireApiKey` is on, an unknown key is a 401 before this runs.

use std::collections::HashSet;

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::Value;

use crate::routes::chat::cors_headers;
use crate::state::AppState;

/// The resolved access context for a restricted key. `None` means unrestricted.
pub struct KeyAccessContext<'a> {
    pub state: &'a AppState,
    pub key_name: String,
    pub allow: Vec<String>,
    sets: std::cell::OnceCell<AllowSets>,
}

struct AllowSets {
    combos: HashSet<String>,
    models: HashSet<String>,
    providers: HashSet<String>,
}

const COMBO_OWNER: &str = key_access_core::KEY_ACCESS_COMBO_OWNER;

fn lower(s: &str) -> String {
    key_access_core::js_to_lower_case(s)
}

/// `extractClientApiKey(request)` — Bearer, `x-api-key`, `x-goog-api-key`, `?key=`.
pub fn extract_client_api_key(headers: &HeaderMap, query_key: Option<&str>) -> Option<String> {
    if let Some(raw) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(rest) = raw.strip_prefix("Bearer ") {
            return Some(rest.to_string());
        }
    }
    for name in ["x-api-key", "x-goog-api-key"] {
        if let Some(v) = headers.get(name).and_then(|v| v.to_str().ok()) {
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    query_key.filter(|k| !k.is_empty()).map(str::to_string)
}

/// `getKeyAccessContext(request)` — `None` when unrestricted.
pub fn context<'a>(
    state: &'a AppState,
    headers: &HeaderMap,
    query_key: Option<&str>,
) -> Option<KeyAccessContext<'a>> {
    let api_key = extract_client_api_key(headers, query_key)?;
    let record = db_repos::api_keys::get_api_key_by_key(&state.db, &api_key)
        .ok()
        .flatten()?;
    let access = record.get("access")?;
    if access.get("restricted") != Some(&Value::Bool(true)) {
        return None;
    }
    let allow = access
        .get("allow")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let key_name = record
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
        .or_else(|| record.get("id").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    Some(KeyAccessContext {
        state,
        key_name,
        allow,
        sets: std::cell::OnceCell::new(),
    })
}

impl KeyAccessContext<'_> {
    fn sets(&self) -> &AllowSets {
        self.sets.get_or_init(|| {
            let resolver = crate::chat::model::ModelResolver::new(&self.state.db);
            let combos: HashSet<String> = db_repos::combos::get_combos(&self.state.db)
                .unwrap_or_default()
                .iter()
                .filter_map(|c| c.get("name").and_then(Value::as_str))
                .map(lower)
                .collect();
            let mut combo_set = HashSet::new();
            let mut models = HashSet::new();
            let mut providers = HashSet::new();
            for entry in &self.allow {
                let key = lower(entry);
                if combos.contains(&key) {
                    combo_set.insert(key);
                    continue;
                }
                let (provider, model) = resolver.model_info(entry);
                if let Some(provider) = provider.filter(|p| !p.is_empty()) {
                    if !model.is_empty() {
                        models.insert(lower(&format!("{provider}/{model}")));
                    }
                }
                if !entry.contains('/') {
                    providers.insert(lower(&crate::chat::accounts::resolve_provider_id(entry)));
                }
            }
            AllowSets {
                combos: combo_set,
                models,
                providers,
            }
        })
    }

    fn is_model_string_allowed(&self, requested: &str) -> bool {
        let resolver = crate::chat::model::ModelResolver::new(&self.state.db);
        let (provider, model) = resolver.model_info(requested);
        match provider.filter(|p| !p.is_empty()) {
            // provider null ⇔ an existing combo with no members (routes nowhere)
            None => self.sets().combos.contains(&lower(requested)),
            Some(provider) => self
                .sets()
                .models
                .contains(&lower(&format!("{provider}/{model}"))),
        }
    }
}

/// The 403 body, with the source's message and the wildcard CORS header.
pub fn denied(ctx: &KeyAccessContext<'_>, requested: &str) -> Response {
    let mut res = (
        StatusCode::FORBIDDEN,
        Json(error_core::build_error_body(
            403,
            Some(&key_access_core::key_access_denied_message(requested)),
        )),
    )
        .into_response();
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    let _ = &ctx.key_name;
    res
}

/// `enforceKeyAccess(ctx, requested)` — the model may be a combo or a model.
pub fn enforce(ctx: Option<&KeyAccessContext<'_>>, requested: &str) -> Option<Response> {
    let ctx = ctx?;
    if requested.is_empty() {
        return Some(denied(ctx, requested));
    }
    let resolver = crate::chat::model::ModelResolver::new(&ctx.state.db);
    let allowed = match resolver.combo_models(requested) {
        Some(_) => ctx.sets().combos.contains(&lower(requested)),
        None => ctx.is_model_string_allowed(requested),
    };
    (!allowed).then(|| denied(ctx, requested))
}

/// `enforceKeyAccessResolved(ctx, requested, provider, model)` — for endpoints
/// that resolve a single provider/model themselves (embeddings, stt, systemone,
/// video, Gemini-native TTS). A missing model is denied: an unverifiable target
/// is not an allowed one.
pub fn enforce_resolved(
    ctx: Option<&KeyAccessContext<'_>>,
    requested: &str,
    provider: Option<&str>,
    model: Option<&str>,
) -> Option<Response> {
    let ctx = ctx?;
    let provider = provider.filter(|p| !p.is_empty());
    let model = model.filter(|m| !m.is_empty());
    let label = if !requested.is_empty() {
        requested.to_string()
    } else {
        match provider {
            Some(p) => format!("{p}/{}", model.unwrap_or("")),
            None => String::new(),
        }
    };
    let (Some(provider), Some(model)) = (provider, model) else {
        return Some(denied(ctx, &label));
    };
    let allowed = ctx
        .sets()
        .models
        .contains(&lower(&format!("{provider}/{model}")));
    (!allowed).then(|| denied(ctx, &label))
}

/// `enforceKeyAccessProvider(ctx, requested, comboModels)` — search/fetch, where
/// the provider IS the model.
pub fn enforce_provider(
    ctx: Option<&KeyAccessContext<'_>>,
    requested: &str,
    combo_models: Option<&[String]>,
) -> Option<Response> {
    let ctx = ctx?;
    if requested.is_empty() {
        return Some(denied(ctx, requested));
    }
    let allowed = match combo_models {
        Some(_) => ctx.sets().combos.contains(&lower(requested)),
        None => ctx
            .sets()
            .providers
            .contains(&lower(&crate::chat::accounts::resolve_provider_id(
                requested,
            ))),
    };
    (!allowed).then(|| denied(ctx, requested))
}

/// `filterModelsListForKey(ctx, list)` — a restricted key sees only the combos
/// and models it may call.
pub fn filter_models_list(ctx: Option<&KeyAccessContext<'_>>, list: Vec<Value>) -> Vec<Value> {
    let Some(ctx) = ctx else {
        return list;
    };
    let resolver = crate::chat::model::ModelResolver::new(&ctx.state.db);
    let mut out = Vec::with_capacity(list.len());
    for entry in list {
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        if entry.get("owned_by").and_then(Value::as_str) == Some(COMBO_OWNER) {
            if ctx.sets().combos.contains(&lower(id)) {
                out.push(entry);
            }
            continue;
        }
        let (provider, model) = resolver.model_info(id);
        let Some(provider) = provider.filter(|p| !p.is_empty()) else {
            continue;
        };
        let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("");
        if key_access_core::KEY_ACCESS_PROVIDER_AS_MODEL_KINDS.contains(&kind) {
            if ctx.sets().providers.contains(&lower(&provider)) {
                out.push(entry);
            }
            continue;
        }
        if ctx
            .sets()
            .models
            .contains(&lower(&format!("{provider}/{model}")))
        {
            out.push(entry);
        }
    }
    out
}

/// Convenience: `Map` of a key's `access` for tests.
#[cfg(test)]
fn access_json(restricted: bool, allow: &[&str]) -> Value {
    let mut m = serde_json::Map::new();
    m.insert("restricted".into(), Value::Bool(restricted));
    m.insert(
        "allow".into(),
        Value::Array(allow.iter().map(|s| Value::String(s.to_string())).collect()),
    );
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_key_read_order_matches_the_guard() {
        let mut h = HeaderMap::new();
        h.insert("x-api-key", "sk-b".parse().unwrap());
        h.insert("x-goog-api-key", "sk-c".parse().unwrap());
        assert_eq!(
            extract_client_api_key(&h, Some("sk-q")).as_deref(),
            Some("sk-b")
        );
        h.insert(
            axum::http::header::AUTHORIZATION,
            "Bearer sk-a".parse().unwrap(),
        );
        assert_eq!(
            extract_client_api_key(&h, Some("sk-q")).as_deref(),
            Some("sk-a")
        );
        assert_eq!(
            extract_client_api_key(&HeaderMap::new(), Some("sk-q")).as_deref(),
            Some("sk-q")
        );
        assert_eq!(extract_client_api_key(&HeaderMap::new(), None), None);
    }

    #[test]
    fn access_shape_round_trips() {
        assert_eq!(
            access_json(true, &["openai/gpt-5"])["restricted"],
            Value::Bool(true)
        );
    }
}
