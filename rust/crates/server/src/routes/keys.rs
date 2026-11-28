//! CRUD for `/api/keys` and `/api/keys/:id`, ported from `src/app/api/keys/**/route.js`.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use db_repos::api_keys::{
    create_api_key, delete_api_key, get_api_key_by_id, get_api_keys, update_api_key,
};
use key_access_core::validate_key_access_input;
use serde_json::{json, Map, Value};
use std::sync::Arc;

use crate::state::AppState;

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    match get_api_keys(&state.db) {
        Ok(keys) => Json(json!({ "keys": keys })).into_response(),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch keys"),
    }
}

async fn create(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    if name.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Name is required");
    }

    let machine_id = match state.machine_id() {
        Some(m) if !m.is_empty() => m,
        _ => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to get machineId from server",
            )
        }
    };

    let key_id = identity::generate_key_id(&mut rand::thread_rng());
    let api_key_secret = std::env::var("API_KEY_SECRET")
        .unwrap_or_else(|_| identity::DEFAULT_API_KEY_SECRET.to_string());
    let now = db_repos::now_iso();

    match create_api_key(&state.db, name, &machine_id, &key_id, &api_key_secret, &now) {
        Ok(api_key) => (
            StatusCode::CREATED,
            Json(json!({
                "key": api_key.get("key").cloned().unwrap_or(Value::Null),
                "name": api_key.get("name").cloned().unwrap_or(Value::Null),
                "id": api_key.get("id").cloned().unwrap_or(Value::Null),
                "machineId": api_key.get("machineId").cloned().unwrap_or(Value::Null),
            })),
        )
            .into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn get_one(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match get_api_key_by_id(&state.db, &id) {
        Ok(Some(key)) => Json(json!({ "key": key })).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "Key not found"),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch key"),
    }
}

async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let existing = match get_api_key_by_id(&state.db, &id) {
        Ok(Some(k)) => k,
        Ok(None) => return err(StatusCode::NOT_FOUND, "Key not found"),
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch key"),
    };
    let _ = existing;

    let mut update_data = Map::new();
    if let Some(is_active) = body.get("isActive") {
        update_data.insert("isActive".into(), is_active.clone());
    }
    if let Some(access) = body.get("access") {
        let checked = validate_key_access_input(access);
        match checked {
            key_access_core::KeyAccessValidation::Ok(v) => {
                update_data.insert(
                    "access".into(),
                    json!({ "restricted": v.restricted, "allow": v.allow }),
                );
            }
            key_access_core::KeyAccessValidation::Err(e) => {
                return err(StatusCode::BAD_REQUEST, &e);
            }
        }
    }

    match update_api_key(&state.db, &id, &Value::Object(update_data)) {
        Ok(Some(updated)) => Json(json!({ "key": updated })).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "Key not found"),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to update key"),
    }
}

async fn remove(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match delete_api_key(&state.db, &id) {
        Ok(true) => Json(json!({ "message": "Key deleted successfully" })).into_response(),
        Ok(false) => err(StatusCode::NOT_FOUND, "Key not found"),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to delete key"),
    }
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/keys", get(list).post(create))
        .route("/api/keys/{id}", get(get_one).put(update).delete(remove))
}
