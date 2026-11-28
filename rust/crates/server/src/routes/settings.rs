//! `src/app/api/settings/require-login/route.js` (ADR-116).
//!
//! Also the settings GET/PATCH route lands here later; this file starts with the
//! public predicate the login page needs before any auth exists.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Json;
use serde_json::{json, Value};
use std::sync::Arc;

use db_repos::settings::get_settings;

use crate::state::AppState;

fn str_field(settings: &Value, key: &str) -> String {
    settings
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

async fn get_require_login(State(state): State<Arc<AppState>>) -> Response {
    let Ok(settings) = get_settings(&state.db, None) else {
        // The source's catch branch: 200 with the safest possible answer.
        return Json(json!({ "requireLogin": true })).into_response();
    };
    let require_login = settings.get("requireLogin") != Some(&Value::Bool(false));
    let tunnel_dashboard_access =
        settings.get("tunnelDashboardAccess") != Some(&Value::Bool(false));
    (
        StatusCode::OK,
        Json(json!({
            "requireLogin": require_login,
            "tunnelDashboardAccess": tunnel_dashboard_access,
            "tunnelUrl": str_field(&settings, "tunnelUrl"),
            "tailscaleUrl": str_field(&settings, "tailscaleUrl"),
        })),
    )
        .into_response()
}

pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new().route("/api/settings/require-login", get(get_require_login))
}
