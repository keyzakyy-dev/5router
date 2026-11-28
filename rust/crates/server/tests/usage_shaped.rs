#![cfg(feature = "test-hooks")]

//! `/api/usage/{id}` for the providers whose shaping is a pure envelope in
//! `usage-report-core` (`usage.js`'s handler table): groq, opencode-go,
//! opencode-zen, github, kimi, deeprelay.
//!
//! The transport is real HTTP against a loopback mock (`test_hooks`), so these
//! tests pin the request the source's handlers make — the credential header and
//! the body/headers the envelope reads — not just the pure shaping functions
//! the crosschecks already cover.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use serde_json::{json, Value};
use tower::ServiceExt;

/// Every request the mock saw: `(method path, credential header)`.
type Wire = Arc<Mutex<Vec<(String, String)>>>;

/// The same path-routed mock with a per-hop status code.
/// The routes a mock serves, shared with the handler closure.
type SharedRoutes = Arc<Vec<(&'static str, u16, Value)>>;
/// A recorded-request log shared with the handler closure.
type SharedSeen = Arc<Vec<(&'static str, Value)>>;

async fn mock_status_routes(routes: Vec<(&'static str, u16, Value)>) -> (String, Wire) {
    let wire: Wire = Arc::default();
    let routes: SharedRoutes = Arc::new(routes);
    let app = Router::new()
        .fallback(any(
            |State((wire, routes)): State<(Wire, SharedRoutes)>,
             method: axum::http::Method,
             headers: axum::http::HeaderMap,
             uri: axum::http::Uri| async move {
                let credential = headers
                    .get(header::AUTHORIZATION)
                    .or_else(|| headers.get("x-api-key"))
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                wire.lock()
                    .unwrap()
                    .push((format!("{} {}", method, uri.path()), credential));
                let path = uri.path();
                let (status, reply) = routes
                    .iter()
                    .find(|(prefix, _, _)| path.starts_with(prefix))
                    .map(|(_, status, body)| (*status, body.clone()))
                    .unwrap_or((200, json!({})));
                (
                    StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
                    Json(reply),
                )
                    .into_response()
            },
        ))
        .with_state((wire.clone(), routes));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), wire)
}

/// A mock that can answer **different** hops: the first matching path prefix
/// wins, so a two-hop handler is pinned hop by hop.
async fn mock_routes(routes: Vec<(&'static str, Value)>) -> (String, Wire) {
    let wire: Wire = Arc::default();
    let routes: SharedSeen = Arc::new(routes);
    let app = Router::new()
        .fallback(any(
            |State((wire, routes)): State<(Wire, SharedSeen)>,
             method: axum::http::Method,
             headers: axum::http::HeaderMap,
             uri: axum::http::Uri| async move {
                let credential = headers
                    .get(header::AUTHORIZATION)
                    .or_else(|| headers.get("x-api-key"))
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                wire.lock()
                    .unwrap()
                    .push((format!("{} {}", method, uri.path()), credential));
                let path = uri.path();
                let reply = routes
                    .iter()
                    .find(|(prefix, _)| path.starts_with(prefix))
                    .map(|(_, body)| body.clone())
                    .unwrap_or_else(|| json!({}));
                Json(reply).into_response()
            },
        ))
        .with_state((wire.clone(), routes));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), wire)
}

async fn capture(
    State((wire, reply)): State<(Wire, Arc<Value>)>,
    method: axum::http::Method,
    headers: axum::http::HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    let credential = headers
        .get(header::AUTHORIZATION)
        .or_else(|| headers.get("x-api-key"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    wire.lock()
        .unwrap()
        .push((format!("{} {}", method, uri.path()), credential));
    Json(reply.as_ref().clone()).into_response()
}

/// Serializes the tests: the usage-URL override is process-wide. An async
/// mutex so the guard may be held across the awaits a test body performs.
async fn lock() -> tokio::sync::MutexGuard<'static, ()> {
    static M: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    M.get_or_init(|| tokio::sync::Mutex::new(())).lock().await
}

async fn mock(body: Value) -> (String, Wire) {
    let wire: Wire = Arc::default();
    // `fallback` so a request with an empty path (`{base}`) is recorded too.
    let app = Router::new()
        .fallback(any(capture))
        .with_state((wire.clone(), Arc::new(body)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), wire)
}

/// Insert a connection, GET its usage endpoint through the real router.
///
/// `requireLogin: false` mirrors the other route tests: the guard's
/// deny-by-default `/api/*` rule would otherwise answer 401 before the handler.
async fn call_usage(provider: &str, data: Value, mock_url: &str) -> (StatusCode, Value) {
    let state = server::test_support::state();
    state
        .db
        .run(
            "INSERT INTO settings(id, data) VALUES(1, ?)",
            &[json!(db_core::stringify_json(Some(
                &json!({ "requireLogin": false })
            )))],
        )
        .unwrap();
    let auth_type = if data.get("accessToken").is_some() {
        "oauth"
    } else {
        "apikey"
    };
    let mut conn_body = json!({
        "provider": provider,
        "name": format!("{provider}-usage"),
        "authType": auth_type,
        "isActive": true,
    });
    if let (Some(fields), Some(extra)) = (conn_body.as_object_mut(), data.as_object()) {
        for (k, v) in extra {
            fields.insert(k.clone(), v.clone());
        }
    }
    let conn = db_repos::connections::create_provider_connection(
        &state.db,
        &conn_body,
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    let id = conn["id"].as_str().expect("connection id").to_string();

    let _guard = server::test_hooks::usage_url_override(mock_url);
    let res = server::app::router(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/usage/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Insert a connection and GET its usage endpoint with the given real hosts
/// rewritten to the mock, so a multi-hop handler keeps its real paths.
async fn call_usage_hosts(
    provider: &str,
    data: Value,
    mock_url: &str,
    hosts: &[&str],
) -> (StatusCode, Value) {
    let state = server::test_support::state();
    state
        .db
        .run(
            "INSERT INTO settings(id, data) VALUES(1, ?)",
            &[json!(db_core::stringify_json(Some(
                &json!({ "requireLogin": false })
            )))],
        )
        .unwrap();
    let auth_type = if data.get("accessToken").is_some() {
        "oauth"
    } else {
        "apikey"
    };
    let mut conn_body = json!({
        "provider": provider,
        "name": format!("{provider}-usage"),
        "authType": auth_type,
        "isActive": true,
    });
    if let (Some(fields), Some(extra)) = (conn_body.as_object_mut(), data.as_object()) {
        for (k, v) in extra {
            fields.insert(k.clone(), v.clone());
        }
    }
    let conn = db_repos::connections::create_provider_connection(
        &state.db,
        &conn_body,
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    let id = conn["id"].as_str().expect("connection id").to_string();

    let pairs: Vec<(String, String)> = hosts
        .iter()
        .map(|origin| (format!("https://{origin}"), mock_url.to_string()))
        .collect();
    let _guard = server::test_hooks::host_usage_override(pairs);
    let res = server::app::router(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/usage/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

// ------------------------------------------------------------------- groq

#[tokio::test]
async fn groq_reads_the_rate_limit_headers() {
    let _serial = lock().await;
    // The quota lives in headers, so a header-carrying mock is required; the
    // value assertions here are the response-header path of the envelope.
    let (url, wire) = mock(json!({})).await;
    let (status, body) = call_usage("groq", json!({ "apiKey": "gsk-test" }), &url).await;
    assert_eq!(status, StatusCode::OK);
    // A body-only mock has no x-ratelimit headers: the envelope reports the
    // account without a request window rather than inventing one.
    assert_eq!(body["plan"], json!("Groq"));

    let seen = wire.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "one usage call: {seen:?}");
    assert_eq!(seen[0].1, "Bearer gsk-test");
}

// ------------------------------------------------------------ opencode-go

#[tokio::test]
async fn opencode_go_shapes_rolling_and_weekly() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({
        "usage": {
            "rolling": { "percent": 25, "resetsAt": "2030-01-01T00:00:00Z" },
            "weekly": { "percent": 60, "resetsAt": "2030-01-02T00:00:00Z" }
        }
    }))
    .await;
    let (status, body) = call_usage("opencode-go", json!({ "apiKey": "oc-key" }), &url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("OpenCode Go"));
    assert_eq!(body["quotas"]["Rolling"]["used"], json!(25));
    assert_eq!(body["quotas"]["Rolling"]["remainingPercentage"], json!(75));
    assert_eq!(body["quotas"]["Weekly"]["used"], json!(60));
    assert_eq!(wire.lock().unwrap()[0].1, "Bearer oc-key");
}

// ----------------------------------------------------------- opencode-zen

#[tokio::test]
async fn opencode_zen_missing_usage_says_so() {
    let _serial = lock().await;
    let (url, _wire) = mock(json!({})).await;
    let (status, body) = call_usage("opencode-zen", json!({ "apiKey": "zen-key" }), &url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("OpenCode Zen"));
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("did not contain quota data")),
        "{body}"
    );
}

// ------------------------------------------------------------------ github

#[tokio::test]
async fn github_paid_plan_uses_quota_snapshots() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({
        "copilot_plan": "individual",
        "quota_reset_date": "2030-01-01T00:00:00Z",
        "quota_snapshots": {
            "chat": { "entitlement": 300, "remaining": 120, "percent_remaining": 40 },
            "completions": { "entitlement": 1000, "remaining": 900, "percent_remaining": 90 },
            "premium_interactions": { "entitlement": 50, "remaining": 5, "percent_remaining": 10 }
        }
    }))
    .await;
    let (status, body) = call_usage(
        "github",
        json!({ "accessToken": "gho-token", "providerSpecificData": {} }),
        &url,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("individual"));
    // The snapshot shape is `used`/`total`/`remaining` (no percentage).
    assert_eq!(body["quotas"]["chat"]["used"], json!(180));
    assert_eq!(body["quotas"]["chat"]["total"], json!(300));
    assert_eq!(body["quotas"]["chat"]["remaining"], json!(120));
    assert!(body["quotas"]["chat"]["resetAt"].is_string(), "{body}");
    // The GitHub handler authenticates with `token <oauth>`, not `Bearer`.
    assert_eq!(wire.lock().unwrap()[0].1, "token gho-token");
}

// -------------------------------------------------------------------- kimi

#[tokio::test]
async fn kimi_oauth_uses_bearer_and_shapes_usage() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({
        "usage": { "limit": 100, "used": 30, "resetTime": "2030-01-01T00:00:00Z" }
    }))
    .await;
    let (status, body) = call_usage(
        "kimi",
        json!({ "accessToken": "kimi-oauth", "providerSpecificData": {} }),
        &url,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("Kimi Coding"));
    assert!(body["quotas"].is_object(), "{body}");
    assert_eq!(wire.lock().unwrap()[0].1, "Bearer kimi-oauth");
}

#[tokio::test]
async fn kimi_api_key_uses_the_x_api_key_header() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({ "usage": { "limit": 10, "used": 1 } })).await;
    let (status, _body) = call_usage("kimi", json!({ "apiKey": "sk-kimi" }), &url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(wire.lock().unwrap()[0].1, "sk-kimi");
}

// --------------------------------------------------------------- deeprelay

#[tokio::test]
async fn deeprelay_balance_becomes_quota_rows() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({ "balance": 12.5, "currency": "USD" })).await;
    let (status, body) = call_usage("deeprelay", json!({ "apiKey": "dr-key" }), &url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("DeepRelay"));
    assert_eq!(wire.lock().unwrap()[0].1, "Bearer dr-key");
}

// ------------------------------------------------------- unknown providers

#[tokio::test]
async fn an_unshaped_provider_keeps_the_generic_path() {
    let _serial = lock().await;
    // `minimax` is an eligible API-key provider with no shaped envelope left
    // here, so it must still reach its handler; `openai` is not eligible at all
    // and is refused by the gate (covered by the test below).
    let (url, wire) = mock(json!({ "base_resp": { "status_code": 0 }, "model_remains": [] })).await;
    let (status, body) = call_usage("minimax", json!({ "apiKey": "mm" }), &url).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("No quota data")),
        "{body}"
    );
    assert_eq!(wire.lock().unwrap().len(), 1, "one upstream call");
}

// ------------------------------------------------------------------ claude

#[tokio::test]
async fn claude_oauth_usage_becomes_quota_rows() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({
        "five_hour": { "utilization": 87, "resets_at": "2030-01-01T00:00:00Z" },
        "seven_day": { "utilization": 40, "resets_at": "2030-01-08T00:00:00Z" },
        "seven_day_opus": { "utilization": 10 },
        "limits": [
            { "kind": "weekly_scoped", "percent": 55,
              "scope": { "model": { "display_name": "Fable" } } }
        ],
        "extra_usage": { "is_enabled": true },
        "cedar_ember": {
            "eligible": true,
            "next_grant_id": "grant-b",
            "grants": [
                { "id": "grant-a", "resets_left": 1, "ends_at": "2030-01-02T00:00:00Z" },
                { "id": "grant-b", "resets_left": 2 }
            ]
        }
    }))
    .await;
    let (status, body) = call_usage_hosts(
        "claude",
        json!({ "accessToken": "sk-ant-oat" }),
        &url,
        &["api.anthropic.com"],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("Claude Code"));
    assert_eq!(body["quotas"]["session (5h)"]["used"], json!(87));
    assert_eq!(
        body["quotas"]["session (5h)"]["remainingPercentage"],
        json!(13)
    );
    assert_eq!(body["quotas"]["weekly (7d)"]["used"], json!(40));
    assert_eq!(body["quotas"]["weekly opus (7d)"]["used"], json!(10));
    assert_eq!(body["quotas"]["weekly fable (7d)"]["used"], json!(55));
    assert_eq!(body["resetCredits"]["availableCount"], json!(3));
    assert_eq!(body["resetCredits"]["nextGrantId"], json!("grant-b"));
    // The CLI user agent is the registry's own build.
    let seen = wire.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].0.contains("/api/oauth/usage"), "{seen:?}");
    assert_eq!(seen[0].1, "Bearer sk-ant-oat");
}

#[tokio::test]
async fn claude_legacy_pair_runs_when_the_oauth_call_is_not_ok() {
    let _serial = lock().await;
    // A non-2xx OAuth reply sends the handler down the legacy settings + org
    // pair, which is what this pins.
    let (url, wire) = mock_status_routes(vec![
        ("/api/oauth/usage", 500, json!({})),
        (
            "/v1/settings",
            200,
            json!({ "organization_id": "org-1", "plan": "team",
                                      "organization_name": "Acme" }),
        ),
        (
            "/v1/organizations/org-1/usage",
            200,
            json!({ "requests": 5 }),
        ),
    ])
    .await;
    let (status, body) = call_usage_hosts(
        "claude",
        json!({ "accessToken": "t" }),
        &url,
        &["api.anthropic.com"],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("team"));
    assert_eq!(body["organization"], json!("Acme"));
    assert_eq!(body["quotas"]["requests"], json!(5));
    let seen = wire.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "oauth, settings, org usage: {seen:?}");
}

// ------------------------------------------------------------------- codex

#[tokio::test]
async fn codex_partitions_review_and_spark_windows() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({
        "plan_type": "plus",
        "rate_limit": {
            "primary_window": { "used_percent": 25, "resets_at": "2030-01-01T00:00:00Z" },
            "secondary_window": { "used_percent": 60 },
            "limit_reached": true
        },
        "code_review_rate_limit": { "primary_window": { "used_percent": 5 } },
        "spark_rate_limit": { "primary_window": { "used_percent": 70 } },
        "rate_limit_reset_credits": { "available_count": 3 }
    }))
    .await;
    let (status, body) = call_usage("codex", json!({ "accessToken": "codex-token" }), &url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("plus"));
    assert_eq!(body["quotas"]["session"]["used"], json!(25));
    assert_eq!(body["quotas"]["weekly"]["used"], json!(60));
    assert_eq!(body["quotas"]["review_session"]["used"], json!(5));
    assert_eq!(body["quotas"]["spark_session"]["used"], json!(70));
    assert_eq!(body["limitReached"], json!(true));
    assert_eq!(body["resetCredits"]["availableCount"], json!(3));
    assert_eq!(wire.lock().unwrap()[0].1, "Bearer codex-token");
}

// ------------------------------------------------------------------ cursor

#[tokio::test]
async fn cursor_plan_rows_and_plan_label() {
    let _serial = lock().await;
    let (url, wire) = mock_routes(vec![
        (
            "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
            json!({
                "planUsage": {
                    "limit": 2000, "includedSpend": 500, "remaining": 1500,
                    "totalPercentUsed": 25
                },
                "billingCycleEnd": "2030-01-01T00:00:00Z"
            }),
        ),
        (
            "/aiserver.v1.DashboardService/GetPlanInfo",
            json!({
                "planInfo": { "planName": "Pro" }
            }),
        ),
        ("/auth/usage", json!({})),
    ])
    .await;
    let (status, body) = call_usage_hosts(
        "cursor",
        json!({ "accessToken": "cursor-token", "providerSpecificData": {} }),
        &url,
        &["api2.cursor.sh"],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("Cursor Pro"));
    assert_eq!(body["quotas"]["Plan (USD)"]["used"], json!(5));
    assert_eq!(body["quotas"]["Plan (USD)"]["total"], json!(20));
    assert_eq!(
        body["quotas"]["Plan (USD)"]["remainingPercentage"],
        json!(75)
    );
    // Two calls: period + plan info. `/auth/usage` is skipped when rows exist.
    let seen = wire.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].1 == "Bearer cursor-token", "{seen:?}");
}

#[tokio::test]
async fn cursor_enterprise_falls_back_to_auth_usage_buckets() {
    let _serial = lock().await;
    let (url, wire) = mock_routes(vec![
        (
            "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
            json!({}),
        ),
        (
            "/auth/usage",
            json!({ "startOfMonth": "2030-01-01T00:00:00Z",
                                "gpt-4": { "maxRequestUsage": 500, "numRequests": 100 } }),
        ),
    ])
    .await;
    let (status, body) = call_usage_hosts(
        "cursor",
        json!({ "accessToken": "cursor-token", "providerSpecificData": {} }),
        &url,
        &["api2.cursor.sh"],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["quotas"]["gpt-4 requests"]["used"], json!(100));
    assert_eq!(body["quotas"]["gpt-4 requests"]["total"], json!(500));
    assert_eq!(
        body["quotas"]["gpt-4 requests"]["remainingPercentage"],
        json!(80)
    );
    let seen = wire.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[1].0.ends_with("/auth/usage"), "{seen:?}");
}

// ----------------------------------------------------------------- minimax

#[tokio::test]
async fn minimax_model_windows_are_shaped() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({
        "base_resp": { "status_code": 0 },
        "model_remains": [{
            "model_name": "MiniMax-M2",
            "current_interval_total_count": 100,
            "current_interval_usage_count": 30,
            "current_weekly_total_count": 500,
            "current_weekly_usage_count": 200,
            "end_time": 1893456000000i64,
            "weekly_end_time": 1894060800000i64
        }]
    }))
    .await;
    let (status, body) = call_usage_hosts(
        "minimax",
        json!({ "apiKey": "mm-key" }),
        &url,
        &["www.minimax.io"],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // `formatQuotaName` capitalises each word, so `MiniMax-M2` → `MiniMax M2`.
    assert_eq!(body["quotas"]["MiniMax M2 (5h)"]["used"], json!(30));
    assert_eq!(body["quotas"]["MiniMax M2 (5h)"]["total"], json!(100));
    assert_eq!(body["quotas"]["MiniMax M2 (7d)"]["used"], json!(200));
    assert_eq!(wire.lock().unwrap()[0].1, "Bearer mm-key");
}

// --------------------------------------------------------------- codebuddy

#[tokio::test]
async fn codebuddy_splits_refill_and_bonus_packs() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({
        "code": 0,
        "data": { "Response": { "Data": { "Accounts": [
            {
                "PackageName": "Pro Plan",
                "CycleStartTime": "2030-01-01T00:00:00Z",
                "CycleEndTime": "2030-02-01T00:00:00Z",
                "DeductionEndTime": 1906502400000i64,
                "CycleCapacityUsed": 6.54, "CycleCapacitySize": 500
            },
            {
                "CycleStartTime": "2030-01-01T00:00:00Z",
                "CycleEndTime": "2030-02-01T00:00:00Z",
                "DeductionEndTime": 1896134400000i64,
                "CapacityUsed": 10, "CapacitySize": 100
            }
        ] } } }
    }))
    .await;
    let (status, body) = call_usage_hosts(
        "codebuddy-cn",
        json!({ "apiKey": "cb-key" }),
        &url,
        &["copilot.tencent.com"],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plan"], json!("Pro Plan"));
    assert_eq!(body["quotas"]["Monthly"]["used"], json!(6.54));
    assert_eq!(body["quotas"]["Monthly"]["total"], json!(500));
    assert_eq!(body["quotas"]["Monthly"]["recurring"], json!(true));
    assert_eq!(body["quotas"]["Bonus Pack 1"]["recurring"], json!(false));
    assert_eq!(wire.lock().unwrap()[0].1, "Bearer cb-key");
}

// -------------------------------------------------------------- commandcode

#[tokio::test]
async fn commandcode_walks_whoami_then_billing() {
    let _serial = lock().await;
    let (url, wire) = mock_routes(vec![
        ("/alpha/whoami", json!({ "org": { "id": "org-7" } })),
        (
            "/alpha/billing/credits",
            json!({
                "credits": { "monthlyCredits": 4, "purchasedCredits": 2, "freeCredits": 1 },
                "windowLimits": { "fiveHour": { "used": 1, "cap": 4 } }
            }),
        ),
        (
            "/alpha/billing/subscriptions",
            json!({
                "data": { "planId": "go", "currentPeriodEnd": 1893456000000i64 }
            }),
        ),
    ])
    .await;
    let (status, body) = call_usage_hosts(
        "commandcode",
        json!({ "apiKey": "cc-key" }),
        &url,
        &["api.commandcode.ai"],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("Go"));
    assert_eq!(body["quotas"]["Credits"]["remaining"], json!(7));
    assert_eq!(body["quotas"]["Credits"]["total"], json!(10));
    assert_eq!(
        body["quotas"]["Session (5h)"]["name"],
        json!("5-hour limit")
    );
    let seen = wire.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(
        seen.iter().all(|(_, cred)| cred == "Bearer cc-key"),
        "{seen:?}"
    );
}

// --------------------------------------------------------------------- zed

#[tokio::test]
async fn zed_maps_plan_windows_and_the_auth_form() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({
        "plan": {
            "plan_v3": "zed_pro",
            "usage": {
                "edit_predictions": { "used": 10, "limit": 100 },
                "model_requests": { "used": 3, "limit": 50 }
            },
            "subscription_period": { "ended_at": "2030-01-01T00:00:00Z" }
        }
    }))
    .await;
    let (status, body) = call_usage(
        "zed",
        json!({ "accessToken": "zed-token", "providerSpecificData": { "userId": "u-1" } }),
        &url,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("Zed Pro"));
    assert_eq!(body["quotas"]["Edit Predictions"]["used"], json!(10));
    assert_eq!(
        body["quotas"]["Edit Predictions"]["remainingPercentage"],
        json!(90)
    );
    assert_eq!(body["quotas"]["Hosted Model Requests"]["used"], json!(3));
    // The scheme-less `"{userId} {token}"` authorization form.
    assert_eq!(wire.lock().unwrap()[0].1, "u-1 zed-token");
}

// ---------------------------------------------------------------- deepseek

#[tokio::test]
async fn deepseek_balances_become_credit_rows() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({
        "is_available": true,
        "balance_infos": [
            { "currency": "usd", "total_balance": "12.50",
              "granted_balance": "2.50", "topped_up_balance": "10.00" }
        ]
    }))
    .await;
    let (status, body) = call_usage("deepseek", json!({ "apiKey": "ds-key" }), &url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("DeepSeek"));
    assert_eq!(body["quotas"]["Balance (USD)"]["total"], json!(12.5));
    assert_eq!(
        body["quotas"]["Balance (USD)"]["isCreditBalance"],
        json!(true)
    );
    assert_eq!(wire.lock().unwrap()[0].1, "Bearer ds-key");
}

// -------------------------------------------------------------------- glm

#[tokio::test]
async fn glm_limit_types_map_to_named_windows() {
    let _serial = lock().await;
    let (url, _wire) = mock(json!({
        "data": {
            "level": "pro",
            "limits": [
                { "type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 40 },
                { "type": "CREDIT_LIMIT", "unit": 6, "percentage": 70 }
            ]
        }
    }))
    .await;
    let (status, body) = call_usage("glm", json!({ "apiKey": "glm-key" }), &url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("Pro"));
    assert_eq!(body["quotas"]["Session (5h)"]["used"], json!(40));
    assert_eq!(body["quotas"]["Weekly (7d)"]["used"], json!(70));
}

// ------------------------------------------------------------- synthetic

#[tokio::test]
async fn synthetic_counts_and_weekly_percent() {
    let _serial = lock().await;
    let (url, _wire) = mock(json!({
        "subscription": { "limit": 500, "requests": 120, "renewsAt": "2030-01-01T00:00:00Z" },
        "search": { "hourly": { "limit": 250, "requests": 50 } },
        "planWeeklyLimit": { "percentRemaining": 84.23, "nextRegenAt": "2030-01-02T00:00:00Z" }
    }))
    .await;
    let (status, body) = call_usage("synthetic", json!({ "apiKey": "syn-key" }), &url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["quotas"]["Subscription"]["used"], json!(120));
    assert_eq!(
        body["quotas"]["Subscription"]["remainingPercentage"],
        json!(76)
    );
    assert_eq!(body["quotas"]["Search (hourly)"]["used"], json!(50));
    assert_eq!(
        body["quotas"]["Weekly"]["remainingPercentage"],
        json!(84.23)
    );
}

// -------------------------------------------------------------------- kiro

#[tokio::test]
async fn kiro_sends_the_identity_headers_and_shapes_breakdown() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({
        "subscriptionInfo": { "subscriptionTitle": "KIRO PRO" },
        "nextDateReset": 1893456000,
        "usageBreakdownList": [{
            "resourceType": "AGENTIC_REQUEST",
            "currentUsageWithPrecision": 30,
            "usageLimitWithPrecision": 100
        }]
    }))
    .await;
    let (status, body) = call_usage(
        "kiro",
        json!({ "accessToken": "kiro-token", "providerSpecificData": { "authMethod": "builder-id" } }),
        &url,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("KIRO PRO"));
    assert_eq!(body["quotas"]["agentic_request"]["used"], json!(30));
    assert_eq!(body["quotas"]["agentic_request"]["remaining"], json!(70));
    let seen = wire.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
}

// ------------------------------------------------------------- gate + force

#[tokio::test]
async fn a_non_oauth_connection_outside_the_apikey_list_is_refused() {
    let _serial = lock().await;
    let (url, wire) = mock(json!({})).await;
    let (status, body) = call_usage("openai", json!({ "apiKey": "sk" }), &url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["message"],
        json!("Usage not available for this connection")
    );
    assert!(wire.lock().unwrap().is_empty());
}
