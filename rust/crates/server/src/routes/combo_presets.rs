//! `/api/combos/presets` (ADR-133) — the Cursor/Claude combo presets, from
//! `src/lib/comboPresets.js` + `src/app/api/combos/presets/route.js`.
//!
//! A preset is a combo whose name is a client-native model id (`gpt-5`, `opus`)
//! and whose single member is the same model with its 5Router prefix — so a
//! client that sends its own model id still routes.
//!
//! The Cursor list prefers a **live** catalog from the first active Cursor
//! connection and falls back to the static registry, exactly as the source does.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/api/combos/presets", get(preview).post(create))
}

const CURSOR_ALIAS: &str = "cu";
const CLAUDE_ALIAS: &str = "cc";
/// `CLAUDE_EXTRA_ALIAS_TARGETS`.
const CLAUDE_EXTRA: &[(&str, &str)] = &[
    ("default", "cc/claude-sonnet-5"),
    ("opusplan", "cc/claude-opus-5"),
];
/// `CLI_TOOLS.claude.defaultModels` (alias, default value).
const CLAUDE_DEFAULT_MODELS: &[(&str, &str)] = &[
    ("fable", "cc/claude-fable-5"),
    ("opus", "cc/claude-opus-5"),
    ("sonnet", "cc/claude-sonnet-5"),
    ("haiku", "cc/claude-haiku-4-5-20251001"),
];

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// `isValidComboPresetName(name)` — `/^[a-zA-Z0-9_.\-]+$/`.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// `pushItem(name, models, seen)`.
fn push_item(name: &str, models: Vec<String>, seen: &mut Vec<String>, out: &mut Vec<Value>) {
    if !is_valid_name(name) || seen.iter().any(|s| s == name) || models.is_empty() {
        return;
    }
    seen.push(name.to_string());
    out.push(json!({ "name": name, "models": models }));
}

/// `itemsFromProviderModels(modelList, providerAlias, seen)`.
fn items_from_provider_models(
    list: Option<&Value>,
    alias: &str,
    seen: &mut Vec<String>,
    out: &mut Vec<Value>,
) {
    let Some(list) = list.and_then(Value::as_array) else {
        return;
    };
    for entry in list {
        let id = match entry {
            Value::String(s) => Some(s.as_str()),
            other => other.get("id").and_then(Value::as_str),
        };
        let Some(id) = id else { continue };
        push_item(id, vec![format!("{alias}/{id}")], seen, out);
    }
}

/// `buildCursorPresetItems({ liveModels })`.
pub fn cursor_preset_items(live: Option<&Value>) -> Vec<Value> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    let source = live
        .filter(|v| v.as_array().map(|a| !a.is_empty()).unwrap_or(false))
        .cloned()
        .or_else(|| provider_registry::models_for(CURSOR_ALIAS));
    items_from_provider_models(source.as_ref(), CURSOR_ALIAS, &mut seen, &mut out);
    out
}

/// `buildClaudePresetItems()`.
pub fn claude_preset_items() -> Vec<Value> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    let static_list = provider_registry::models_for(CLAUDE_ALIAS);
    items_from_provider_models(static_list.as_ref(), CLAUDE_ALIAS, &mut seen, &mut out);
    for (alias, target) in CLAUDE_DEFAULT_MODELS {
        push_item(alias, vec![(*target).to_string()], &mut seen, &mut out);
    }
    for (alias, target) in CLAUDE_EXTRA {
        if seen.iter().any(|s| s == alias) {
            continue;
        }
        push_item(alias, vec![(*target).to_string()], &mut seen, &mut out);
    }
    out
}

/// `buildPresetItems(source, {liveModels, existingNames})`.
pub fn preset_items(source: &str, live: Option<&Value>, existing: &[String]) -> Vec<Value> {
    let items = if source == "cursor" {
        cursor_preset_items(live)
    } else if source == "claude" {
        claude_preset_items()
    } else {
        Vec::new()
    };
    items
        .into_iter()
        .map(|mut item| {
            let exists = item
                .get("name")
                .and_then(Value::as_str)
                .map(|n| existing.iter().any(|e| e == n))
                .unwrap_or(false);
            if let Some(obj) = item.as_object_mut() {
                obj.insert("exists".into(), Value::Bool(exists));
            }
            item
        })
        .collect()
}

fn parse_source(value: Option<&str>) -> Option<&'static str> {
    match value {
        Some("cursor") => Some("cursor"),
        Some("claude") => Some("claude"),
        _ => None,
    }
}

#[derive(serde::Deserialize, Default)]
struct PreviewQuery {
    source: Option<String>,
}

fn existing_names(state: &AppState) -> Vec<String> {
    db_repos::combos::get_combos(&state.db)
        .map(|list| {
            list.iter()
                .filter_map(|c| c.get("name").and_then(Value::as_str).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// `fetchCursorLiveModels()` — the active Cursor connection's live catalog,
/// else `None` (which falls back to the static list).
async fn cursor_live_models(state: &AppState) -> Option<Value> {
    let conns = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some("cursor"),
            is_active: None,
        },
    )
    .ok()?;
    let conn = conns
        .into_iter()
        .find(|c| c.get("isActive") != Some(&Value::Bool(false)))?;
    let access_token = conn.get("accessToken").and_then(Value::as_str)?;
    let psd = conn
        .get("providerSpecificData")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let _ = &psd;
    // The live catalog comes from Cursor's `GetUsableModels`; the URL and the
    // payload parser live in `cursor-models-core`.
    let url = cursor_models_core::cursor_models_url()?;
    let res = state
        .http
        .post(&url)
        .timeout(std::time::Duration::from_secs(15))
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let bytes = res.bytes().await.ok()?;
    let models = cursor_models_core::parse_cursor_usable_models(&bytes);
    (!models.is_empty()).then(|| Value::Array(models))
}

async fn resolve_items(state: &AppState, source: &str) -> Vec<Value> {
    let existing = existing_names(state);
    let live = if source == "cursor" {
        cursor_live_models(state).await
    } else {
        None
    };
    preset_items(source, live.as_ref(), &existing)
}

async fn preview(State(state): State<Arc<AppState>>, Query(q): Query<PreviewQuery>) -> Response {
    let Some(source) = parse_source(q.source.as_deref()) else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "source must be 'cursor' or 'claude'",
        );
    };
    let items = resolve_items(&state, source).await;
    let to_create = items
        .iter()
        .filter(|i| i.get("exists") == Some(&Value::Bool(false)))
        .count();
    let to_skip = items
        .iter()
        .filter(|i| i.get("exists") == Some(&Value::Bool(true)))
        .count();
    Json(json!({
        "source": source,
        "items": items,
        "toCreate": to_create,
        "toSkip": to_skip,
    }))
    .into_response()
}

async fn create(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(source) = parse_source(body.get("source").and_then(Value::as_str)) else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "source must be 'cursor' or 'claude'",
        );
    };
    let items = resolve_items(&state, source).await;
    let now = db_repos::now_iso();
    let mut created: Vec<Value> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for item in items {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if item.get("exists") == Some(&Value::Bool(true)) {
            skipped.push(name);
            continue;
        }
        let payload = json!({
            "name": name,
            "models": item.get("models").cloned().unwrap_or(json!([])),
        });
        match db_repos::combos::create_combo(&state.db, &payload, &now) {
            Ok(combo) => created.push(combo),
            Err(e) => {
                return err_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("Failed to create combo preset {name}: {e}"),
                )
            }
        }
    }
    Json(json!({
        "source": source,
        "created": created,
        "skipped": skipped,
        "createdCount": created.len(),
        "skippedCount": skipped.len(),
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_the_source_charset() {
        assert!(is_valid_name("gpt-5"));
        assert!(is_valid_name("claude_opus.1"));
        assert!(!is_valid_name(""));
        assert!(!is_valid_name("has space"));
        assert!(!is_valid_name("path/../x"));
    }

    #[test]
    fn cursor_items_prefer_live_models() {
        let live = json!([{ "id": "composer-1" }, "gpt-5"]);
        let items = cursor_preset_items(Some(&live));
        assert_eq!(items[0]["name"], json!("composer-1"));
        assert_eq!(items[0]["models"][0], json!("cu/composer-1"));
        assert_eq!(items[1]["name"], json!("gpt-5"));
    }

    #[test]
    fn claude_items_carry_the_alias_targets() {
        let items = claude_preset_items();
        let find = |name: &str| {
            items
                .iter()
                .find(|i| i.get("name").and_then(Value::as_str) == Some(name))
                .cloned()
        };
        assert_eq!(
            find("default").unwrap()["models"][0],
            json!("cc/claude-sonnet-5")
        );
        assert_eq!(
            find("opusplan").unwrap()["models"][0],
            json!("cc/claude-opus-5")
        );
        assert_eq!(
            find("fable").unwrap()["models"][0],
            json!("cc/claude-fable-5")
        );
    }

    #[test]
    fn existing_names_are_flagged_not_filtered() {
        let existing = vec!["default".to_string()];
        let items = preset_items("claude", None, &existing);
        let default = items
            .iter()
            .find(|i| i.get("name").and_then(Value::as_str) == Some("default"))
            .unwrap();
        assert_eq!(default["exists"], json!(true));
        assert_eq!(items.len(), claude_preset_items().len());
    }
}
