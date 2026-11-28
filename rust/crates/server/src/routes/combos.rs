//! CRUD for `/api/combos` and `/api/combos/:id`, ported from the JS routes.

use crate::state::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use db_repos::combos::{
    create_combo, delete_combo, get_combo_by_id, get_combo_by_name, get_combos, update_combo,
};
use serde_json::{json, Value};
use std::sync::Arc;

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}
fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error":msg}))).into_response()
}

async fn list(State(s): State<Arc<AppState>>) -> Response {
    match get_combos(&s.db) {
        Ok(v) => Json(json!({"combos":v})).into_response(),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch combos"),
    }
}
async fn create(State(s): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    if name.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Name is required");
    }
    if !valid_name(name) {
        return err(
            StatusCode::BAD_REQUEST,
            "Name can only contain letters, numbers, -, _ and .",
        );
    }
    if get_combo_by_name(&s.db, name).ok().flatten().is_some() {
        return err(StatusCode::BAD_REQUEST, "Combo name already exists");
    }
    let data = json!({"name":name,"models":body.get("models").cloned().filter(|v| !v.is_null()).unwrap_or_else(||json!([])),"kind":body.get("kind").cloned().filter(|v| !v.is_null()).unwrap_or(Value::Null)});
    match create_combo(&s.db, &data, &db_repos::now_iso()) {
        Ok(v) => (StatusCode::CREATED, Json(v)).into_response(),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to create combo"),
    }
}
async fn get_one(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match get_combo_by_id(&s.db, &id) {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "Combo not found"),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch combo"),
    }
}
async fn update(
    State(s): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Some(name) = body.get("name").and_then(Value::as_str) {
        if !valid_name(name) {
            return err(
                StatusCode::BAD_REQUEST,
                "Name can only contain letters, numbers, -, _ and .",
            );
        }
        if let Ok(Some(v)) = get_combo_by_name(&s.db, name) {
            if v.get("id").and_then(Value::as_str) != Some(&id) {
                return err(StatusCode::BAD_REQUEST, "Combo name already exists");
            }
        }
    }
    match update_combo(&s.db, &id, &body, &db_repos::now_iso()) {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "Combo not found"),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to update combo"),
    }
}
async fn remove(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match delete_combo(&s.db, &id) {
        Ok(true) => Json(json!({"success":true})).into_response(),
        Ok(false) => err(StatusCode::NOT_FOUND, "Combo not found"),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to delete combo"),
    }
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/combos", get(list).post(create))
        .route("/api/combos/{id}", get(get_one).put(update).delete(remove))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_match_source() {
        assert!(valid_name("a_b.c-1"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name(""));
    }
}
