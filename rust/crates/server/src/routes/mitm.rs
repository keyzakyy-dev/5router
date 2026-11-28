//! `/api/cli-tools/antigravity-mitm` and its `/alias` sibling (ADR-133).
//!
//! The MITM manager itself (certificate authority, DNS interception, the proxy
//! server) is out of scope for this port — it is the same helper-process class as
//! the tunnel/tray pieces, and `MIGRATION_PLAN.md` keeps it as a JS helper. What
//! this module **does** own is the dashboard contract those routes expose:
//!
//! * `GET /antigravity-mitm` reports the manager's status shape, with `running:
//!   false` and every capability flag derived from what this process knows;
//! * `POST /antigravity-mitm` validates the router base URL exactly as the source
//!   does and answers `501 mitm_manager_unavailable`, because starting the proxy
//!   requires the helper;
//! * `/alias` is fully implemented — it is just the `mitmAlias` kv table, and the
//!   dashboard's model mappings survive a restart because they live in SQLite.
//!
//! Answering 501 for start/stop is deliberate: reporting `running: true` without a
//! proxy would make the dashboard claim traffic is being intercepted when it is
//! not.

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
    Router::new()
        .route(
            "/api/cli-tools/antigravity-mitm",
            get(status)
                .post(start)
                .delete(stop_with_body)
                .patch(toggle_dns),
        )
        .route(
            "/api/cli-tools/antigravity-mitm/alias",
            get(alias_get).put(alias_put),
        )
}

const DEFAULT_ROUTER_BASE: &str = "http://localhost:60606";

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// `normalizeMitmRouterBaseUrlInput(input)` — empty means the default; a
/// non-http(s) scheme is an error.
pub fn normalize_router_base(input: Option<&str>) -> Result<String, &'static str> {
    let Some(raw) = input else {
        return Ok(DEFAULT_ROUTER_BASE.to_string());
    };
    let trimmed = raw.trim().trim_end_matches('/').to_string();
    if trimmed.is_empty() {
        return Ok(DEFAULT_ROUTER_BASE.to_string());
    }
    let parsed = reqwest::Url::parse(&trimmed).map_err(|_| "Invalid MITM router URL")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("MITM router URL must use http or https");
    }
    Ok(trimmed)
}

async fn status() -> Response {
    // No MITM helper runs under this binary, so every capability is false and the
    // shape is the one the dashboard's card reads.
    Json(json!({
        "running": false,
        "pid": Value::Null,
        "certExists": false,
        "certTrusted": false,
        "dnsStatus": {},
        "hasCachedPassword": false,
        "isWin": cfg!(windows),
        "isAdmin": false,
        "requiresSudoPassword": false,
        "routerBaseUrl": DEFAULT_ROUTER_BASE,
    }))
    .into_response()
}

async fn start(body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    if let Err(e) = normalize_router_base(body.get("routerBaseUrl").and_then(Value::as_str)) {
        return err_json(StatusCode::BAD_REQUEST, e);
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "code": "mitm_manager_unavailable",
            "error": "The MITM proxy runs as a helper process; this build has no manager to start it.",
            "running": false,
        })),
    )
        .into_response()
}

/// `DELETE /api/cli-tools/antigravity-mitm` — stop the MITM server.
///
/// Nothing was started in this build, so stopping is a truthful no-op: the
/// source's success shape with `running: false`.
async fn stop_with_body(body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    if requires_sudo_password(body.get("sudoPassword").and_then(Value::as_str)) {
        return err_json(StatusCode::BAD_REQUEST, "Missing sudoPassword");
    }
    Json(json!({ "success": true, "running": false })).into_response()
}

/// `requiresSudoPassword(pwd)`.
///
/// The source demands one on Linux/macOS (writing DNS entries needs root) and
/// never on Windows (which elevates the whole process instead). An already
/// cached/encrypted password counts as present — this build has neither, so
/// only an explicit body value can satisfy it.
fn requires_sudo_password(provided: Option<&str>) -> bool {
    if cfg!(windows) {
        return false;
    }
    provided.map(str::trim).unwrap_or("").is_empty()
}

/// `PATCH /api/cli-tools/antigravity-mitm` — toggle per-tool DNS or trust the CA.
///
/// The DNS edits and CA install are privileged helpers this build does not
/// ship, so the verbs are validated (a malformed action is a 400, as in the
/// source) and then answered with the source's "unavailable" shape rather than
/// a fabricated success.
async fn toggle_dns(body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let tool = body.get("tool").and_then(Value::as_str).unwrap_or("");
    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    if tool.is_empty() || action.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "tool and action required");
    }
    if requires_sudo_password(body.get("sudoPassword").and_then(Value::as_str)) {
        return err_json(StatusCode::BAD_REQUEST, "Missing sudoPassword");
    }
    if !matches!(action, "enable" | "disable" | "trust-cert") {
        return err_json(
            StatusCode::BAD_REQUEST,
            "action must be enable, disable, or trust-cert",
        );
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "code": "mitm_manager_unavailable",
            "error": "The MITM DNS/CA helpers are not part of this build.",
            "success": false,
        })),
    )
        .into_response()
}

#[derive(serde::Deserialize, Default)]
struct AliasQuery {
    tool: Option<String>,
}

async fn alias_get(State(state): State<Arc<AppState>>, Query(q): Query<AliasQuery>) -> Response {
    let tool = q.tool.as_deref().filter(|t| !t.is_empty());
    match db_repos::alias::get_mitm_alias(&state.db, tool) {
        Ok(aliases) => Json(json!({ "aliases": aliases })).into_response(),
        Err(e) => {
            eprintln!("Error fetching MITM aliases: {e}");
            err_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch aliases")
        }
    }
}

async fn alias_put(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let tool = body.get("tool").and_then(Value::as_str).unwrap_or("");
    let Some(mappings) = body.get("mappings").and_then(Value::as_object) else {
        return err_json(StatusCode::BAD_REQUEST, "tool and mappings required");
    };
    if tool.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "tool and mappings required");
    }
    // Blank values mean "no mapping", not "map to empty".
    let mut filtered = serde_json::Map::new();
    for (alias, model) in mappings {
        if let Some(text) = model.as_str() {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                filtered.insert(alias.clone(), Value::String(trimmed.to_string()));
            }
        }
    }
    let filtered = Value::Object(filtered);
    match db_repos::alias::set_mitm_alias_all(&state.db, tool, &filtered) {
        Ok(()) => Json(json!({ "success": true, "aliases": filtered })).into_response(),
        Err(e) => {
            eprintln!("Error saving MITM aliases: {e}");
            err_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to save aliases")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn router_base_normalization_matches_the_source() {
        assert_eq!(normalize_router_base(None).unwrap(), DEFAULT_ROUTER_BASE);
        assert_eq!(
            normalize_router_base(Some("   ")).unwrap(),
            DEFAULT_ROUTER_BASE
        );
        assert_eq!(
            normalize_router_base(Some("https://router.example.com/")).unwrap(),
            "https://router.example.com"
        );
        assert_eq!(
            normalize_router_base(Some("ftp://router")).unwrap_err(),
            "MITM router URL must use http or https"
        );
        assert_eq!(
            normalize_router_base(Some("not a url")).unwrap_err(),
            "Invalid MITM router URL"
        );
    }
}
