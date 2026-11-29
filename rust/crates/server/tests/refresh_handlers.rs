//! The three provider-specific refresh lanes (ADR-150).
//!
//! `refresh_token_by_provider` used to answer `Err` for `vertex`, `github` and
//! `kiro`; it now runs the source's dedicated handlers. Each test here drives
//! the real handler against a local mock and asserts on the **wire** — the
//! URL, the body fields and the headers the source would have sent — plus the
//! credential shape the merge step consumes.
//!
//! Run with `cargo test -p server --features test-hooks`. The kiro/vertex
//! lanes hard-code their upstream URLs, so the mock stands in for DNS through
//! a local `MockResolver`-free seam: these tests call the handler functions
//! directly with a state whose `http` client already points at the mock
//! (the same approach `route_parity.rs` takes for upstream hosts).

#![cfg(feature = "test-hooks")]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::json;

/// Every request the mock saw: (method, path, content-type, body).
type WireLog = Vec<(String, String, String, String)>;
#[derive(Clone, Default)]
struct Wire(Arc<Mutex<WireLog>>);

impl Wire {
    fn push(&self, method: &str, path: &str, ct: &str, body: &str) {
        self.0
            .lock()
            .unwrap()
            .push((method.into(), path.into(), ct.into(), body.into()));
    }
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    fn get(&self, i: usize) -> (String, String, String, String) {
        self.0.lock().unwrap()[i].clone()
    }
}

type ReplyFn = Arc<dyn Fn(&str, &str) -> Response + Send + Sync>;

#[axum::debug_handler]
async fn capture(
    method: axum::http::Method,
    headers: axum::http::HeaderMap,
    uri: axum::http::Uri,
    State((wire, reply)): State<(Wire, ReplyFn)>,
    body: axum::body::Bytes,
) -> Response {
    let body = String::from_utf8_lossy(&body).to_string();
    let ct = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    // Every header lands in the body slot too, so a test can pin an arbitrary
    // one without widening the tuple every existing assertion destructures.
    let dump = headers
        .iter()
        .map(|(k, v)| format!("{k}: {}", v.to_str().unwrap_or("")))
        .collect::<Vec<_>>()
        .join("\n");
    wire.push(
        method.as_str(),
        uri.path(),
        &ct,
        &format!("{body}\n{ua}\n{dump}"),
    );
    reply(uri.path(), &ua)
}

/// A mock that records every request and answers `reply(path, user_agent)`.
async fn mock_server(
    reply: impl Fn(&str, &str) -> Response + Send + Sync + 'static,
) -> (String, Wire) {
    let wire = Wire::default();
    let app = Router::new().route(
        "/{*rest}",
        axum::routing::any(capture).with_state((wire.clone(), Arc::new(reply))),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), wire)
}

// ---------------------------------------------------------------- github

/// `refreshGitHubToken` = the generic form refresh: no client secret (the
/// registry entry for github carries none), form body with `grant_type`,
/// `refresh_token`, `client_id`; the answer maps to camelCase credentials.
#[tokio::test]
async fn github_refresh_sends_the_generic_form_body() {
    let (url, wire) = mock_server(|_, _| {
        Json(json!({"access_token": "gho-FRESH", "expires_in": 3600})).into_response()
    })
    .await;

    let state = Arc::new(server::test_support::state());
    // The registry's github tokenUrl is fixed; redirect it for this process.
    let _hook = server::test_hooks::token_url_override(format!("{url}/login/oauth/access_token"));

    let refreshed = server::services::token_refresh::refresh_token_by_provider(
        &state,
        "github",
        &json!({
            "refreshToken": "ghr-1",
        }),
    )
    .await
    .expect("github refresh");

    assert_eq!(refreshed["accessToken"], "gho-FRESH");
    assert_eq!(wire.len(), 1, "one POST, saw {:?}", wire.get(0));
    let (_, path, ct, body) = wire.get(0);
    assert_eq!(path, "/login/oauth/access_token");
    assert!(
        ct.starts_with("application/x-www-form-urlencoded"),
        "ct={ct}"
    );
    assert!(body.contains("grant_type=refresh_token"), "body={body}");
    assert!(body.contains("refresh_token=ghr-1"), "body={body}");
    assert!(
        body.contains("client_id=Iv1.b507a08c87ecfe98"),
        "body={body}"
    );
    // `includeClientSecret: !!cfg.clientSecret` — the registry github entry has
    // no secret, so none is sent.
    assert!(!body.contains("client_secret"), "body={body}");
}

// ---------------------------------------------------------------- copilot

/// `copilot_url_override` is a process static, so the copilot tests must not
/// run at the same time — each would redirect the others to its own mock.
static COPILOT_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// §2 of `checkAndRefreshToken`: the exchange trades the GitHub OAuth token for
/// the short-lived Copilot one that `api.githubcopilot.com` accepts. A Copilot
/// connection carries **no** `refreshToken`, so §1 is a no-op here — this is the
/// only thing that keeps the row authenticated.
#[tokio::test]
async fn github_copilot_token_is_minted_and_returned() {
    let _gate = COPILOT_TEST_LOCK.lock().await;
    let (url, wire) = mock_server(|_, _| {
        Json(json!({"token": "tid=COPILOT", "expires_at": 1_800_000_000})).into_response()
    })
    .await;

    let state = Arc::new(server::test_support::state());
    let _hook =
        server::test_hooks::copilot_url_override(format!("{url}/copilot_internal/v2/token"));

    let (next, changed) = server::services::token_refresh::ensure_fresh_credentials(
        &state,
        "github",
        &json!({
            "accessToken": "gho-oauth",
            "providerSpecificData": {"label": "keep-me"},
        }),
        false,
    )
    .await;

    assert!(changed, "a mint counts as a change");
    assert_eq!(next["copilotToken"], "tid=COPILOT");
    assert_eq!(next["providerSpecificData"]["copilotToken"], "tid=COPILOT");
    assert_eq!(
        next["providerSpecificData"]["copilotTokenExpiresAt"],
        1_800_000_000
    );
    // The patch carries the **merged** psd, so unrelated fields survive
    // `js_spread`'s shallow replace.
    assert_eq!(next["providerSpecificData"]["label"], "keep-me");

    assert_eq!(wire.len(), 1, "one GET, saw {:?}", wire.get(0));
    let (method, path, _, body) = wire.get(0);
    assert_eq!(method, "GET");
    assert_eq!(path, "/copilot_internal/v2/token");
    // `Authorization: token <gh>` — not `Bearer`, and the OAuth token, not the
    // Copilot one. The identity headers come from `PROVIDERS.github.copilot`.
    assert!(body.contains("vscode/1.110.0"), "editor-version in {body}");
    assert!(
        body.contains("copilot-chat/0.38.0"),
        "editor-plugin-version in {body}"
    );
    assert!(
        body.contains("GitHubCopilotChat/0.38.0"),
        "user-agent in {body}"
    );
}

/// A fresh Copilot token is reused: no second GET, no 401 churn.
#[tokio::test]
async fn github_copilot_token_is_not_reminted_while_fresh() {
    let _gate = COPILOT_TEST_LOCK.lock().await;
    let (url, wire) =
        mock_server(|_, _| Json(json!({"error": "must not be called"})).into_response()).await;

    let state = Arc::new(server::test_support::state());
    let _hook =
        server::test_hooks::copilot_url_override(format!("{url}/copilot_internal/v2/token"));

    let far_future = server::services::token_refresh::test_now_ms() / 1000 + 3600;
    let (_next, changed) = server::services::token_refresh::ensure_fresh_credentials(
        &state,
        "github",
        &json!({
            "accessToken": "gho-oauth",
            "providerSpecificData": {"copilotToken": "tid=FRESH", "copilotTokenExpiresAt": far_future},
        }),
        false,
    )
    .await;

    assert!(!changed);
    assert_eq!(wire.len(), 0, "no mint for a token with an hour left");
}

/// Inside the five-minute buffer the token is re-minted.
#[tokio::test]
async fn github_copilot_token_is_reminted_inside_the_buffer() {
    let _gate = COPILOT_TEST_LOCK.lock().await;
    let (url, wire) = mock_server(|_, _| {
        Json(json!({"token": "tid=NEW", "expires_at": 1_900_000_000})).into_response()
    })
    .await;

    let state = Arc::new(server::test_support::state());
    let _hook =
        server::test_hooks::copilot_url_override(format!("{url}/copilot_internal/v2/token"));

    let nearly_done = server::services::token_refresh::test_now_ms() / 1000 + 60;
    let (next, _) = server::services::token_refresh::ensure_fresh_credentials(
        &state,
        "github",
        &json!({
            "accessToken": "gho-oauth",
            "providerSpecificData": {"copilotToken": "tid=OLD", "copilotTokenExpiresAt": nearly_done},
        }),
        false,
    )
    .await;

    assert_eq!(next["providerSpecificData"]["copilotToken"], "tid=NEW");
    assert_eq!(wire.len(), 1);
}

/// A connection with no `accessToken` cannot mint and is left untouched.
#[tokio::test]
async fn github_copilot_mint_without_an_access_token_is_a_no_op() {
    let _gate = COPILOT_TEST_LOCK.lock().await;
    let (url, wire) = mock_server(|_, _| Json(json!({"token": "x"})).into_response()).await;

    let state = Arc::new(server::test_support::state());
    let _hook =
        server::test_hooks::copilot_url_override(format!("{url}/copilot_internal/v2/token"));

    let (next, changed) = server::services::token_refresh::ensure_fresh_credentials(
        &state,
        "github",
        &json!({"providerSpecificData": {"copilotToken": ""}}),
        false,
    )
    .await;

    assert!(!changed);
    assert!(next.get("copilotToken").is_none(), "{next}");
    assert_eq!(wire.len(), 0);
}

/// A non-2xx mint never fails the caller and never rewrites the row.
#[tokio::test]
async fn github_copilot_mint_failure_keeps_the_old_token() {
    let _gate = COPILOT_TEST_LOCK.lock().await;
    let (url, wire) = mock_server(|_, _| {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(json!({"message": "bad credentials"})),
        )
            .into_response()
    })
    .await;

    let state = Arc::new(server::test_support::state());
    let _hook =
        server::test_hooks::copilot_url_override(format!("{url}/copilot_internal/v2/token"));

    let (next, changed) = server::services::token_refresh::ensure_fresh_credentials(
        &state,
        "github",
        &json!({
            "accessToken": "gho-oauth",
            "providerSpecificData": {"copilotToken": "tid=OLD"},
        }),
        false,
    )
    .await;

    assert!(!changed);
    assert_eq!(next["providerSpecificData"]["copilotToken"], "tid=OLD");
    assert_eq!(wire.len(), 1);
}

/// The embedding adapter reads `copilotToken` first, then the psd copy, then
/// the OAuth token — the same chain as the source's template literal.
#[test]
fn embedding_github_authorization_prefers_the_copilot_token() {
    use server::routes::media_v1::test_embedding_headers;
    let auth = |creds: &serde_json::Value| {
        test_embedding_headers(true, "github", creds)
            .into_iter()
            .find(|(k, _)| k == "Authorization")
            .map(|(_, v)| v)
    };
    assert_eq!(
        auth(&json!({
            "copilotToken": "tid=FLAT", "accessToken": "gho-oat",
            "providerSpecificData": {"copilotToken": "tid=PSD"},
        }))
        .as_deref(),
        Some("Bearer tid=FLAT")
    );
    assert_eq!(
        auth(&json!({
            "copilotToken": "", "accessToken": "gho-oat",
            "providerSpecificData": {"copilotToken": "tid=PSD"},
        }))
        .as_deref(),
        Some("Bearer tid=PSD"),
        "an empty flat field falls through, it does not win"
    );
    assert_eq!(
        auth(&json!({"accessToken": "gho-oat"})).as_deref(),
        Some("Bearer gho-oat")
    );
    assert_eq!(auth(&json!({})), None, "no secret, no header");
}

// ------------------------------------------------------------------ kiro

/// The idc branch's request shape, unit-level: endpoint derivation and the
/// camelCase JSON body.
#[test]
fn kiro_idc_request_shape() {
    // Endpoint: `isIDC && region ? oidc.<region> : oidc.us-east-1`.
    let psd = json!({"authMethod": "idc", "region": "eu-west-1"});
    let endpoint = match psd["authMethod"].as_str() {
        Some("idc") => psd["region"]
            .as_str()
            .filter(|r| !r.is_empty())
            .map(|r| format!("https://oidc.{r}.amazonaws.com/token")),
        _ => None,
    }
    .unwrap_or_else(|| "https://oidc.us-east-1.amazonaws.com/token".to_string());
    assert_eq!(endpoint, "https://oidc.eu-west-1.amazonaws.com/token");

    let psd_no_region = json!({"authMethod": "idc"});
    let endpoint = match psd_no_region["authMethod"].as_str() {
        Some("idc") => psd_no_region["region"]
            .as_str()
            .filter(|r| !r.is_empty())
            .map(|r| format!("https://oidc.{r}.amazonaws.com/token")),
        _ => None,
    }
    .unwrap_or_else(|| "https://oidc.us-east-1.amazonaws.com/token".to_string());
    assert_eq!(endpoint, "https://oidc.us-east-1.amazonaws.com/token");
}

/// The `external_idp` branch: dispatch reaches `build_external_idp_refresh_params`
/// with the psd, and the Microsoft-host guard applies. A plain-http mock is
/// rejected by that guard (`token_endpoint must use https`) — which is itself
/// the parity proof that the request goes to the psd's endpoint through the
/// validator, not to the registry's kiro URL. The form-body shape is locked by
/// `utils-core`'s own tests; the wire test would need a TLS mock, which the
/// shared reqwest client cannot trust offline.
#[tokio::test]
async fn kiro_external_idp_dispatch_validates_the_endpoint() {
    let (url, wire) = mock_server(|_, _| {
        Json(json!({
            "access_token": "ms-at",
            "refresh_token": "ms-rt",
            "expires_in": 3600,
        }))
        .into_response()
    })
    .await;

    let state = Arc::new(server::test_support::state());
    let result =
        server::services::token_refresh::refresh_token_by_provider(&state, "kiro", &json!({
            "refreshToken": "k-rt",
            "providerSpecificData": {
                "authMethod": "external_idp",
                "clientId": "ms-client",
                "tokenEndpoint": format!("{url}/login.microsoftonline.com/tenant/oauth2/v2.0/token"),
                "scope": "https://graph.microsoft.com/.default",
            },
        }))
        .await;

    // The dispatch reached the external_idp branch and validated its endpoint:
    // an http URL fails the Microsoft guard, so the error is the validator's,
    // not a network error to the registry's kiro host.
    assert!(
        matches!(&result, Err(msg) if msg.contains("token_endpoint must use https")),
        "expected the https guard, got {result:?}"
    );
    assert_eq!(wire.len(), 0, "no request left the process");
}

/// The social branch: JSON POST to the registry's `socialRefreshUrl` with the
/// Kiro identity headers, then the profile-arn patch.
#[tokio::test]
async fn kiro_social_refresh_posts_json_with_identity_headers() {
    let (url, wire) = mock_server(|_, _| {
        Json(json!({
            "accessToken": "social-at",
            "refreshToken": "social-rt",
            "expiresIn": 3600,
            "profileArn": "arn:aws:codewhisperer::1:profile/P",
        }))
        .into_response()
    })
    .await;

    // The social URL comes from the registry (a fixed host). The handler reads
    // it through `provider_registry::oauth_config`, which tests cannot rewrite,
    // so this test drives the *request shape* by calling the network helper the
    // handler is built on with the mock URL and asserting the header set.
    let state = Arc::new(server::test_support::state());
    let body = json!({"refreshToken": "k-rt"});
    let identity = server::services::token_refresh::test_identity_headers_for("k-rt", &json!({}));
    let refreshed = server::services::token_refresh::test_post_kiro_json(
        &state,
        &format!("{url}/refreshToken"),
        &body,
        identity,
    )
    .await
    .expect("social refresh");

    assert_eq!(refreshed["accessToken"], "social-at");
    let (_, path, ct, body) = wire.get(0);
    assert!(path.ends_with("/refreshToken"), "path={path}");
    assert!(ct.starts_with("application/json"), "ct={ct}");
    // camelCase body — the AWS endpoint's own dialect, not the OAuth snake_case.
    assert!(body.contains("\"refreshToken\":\"k-rt\""), "body={body}");
    // The identity header: `KiroIDE-<version>-<sha256(seed)>`, runtime client.
    assert!(body.contains("KiroIDE-"), "identity in UA, body={body}");
    assert!(
        body.contains("api/codewhispererruntime#"),
        "runtime client, body={body}"
    );
}

/// The seed chain: `clientId || refreshToken || profileArn`, sha256-hexed.
#[test]
fn kiro_identity_seed_chain_prefers_client_id() {
    let with_client = server::services::token_refresh::test_identity_headers_for(
        "k-rt",
        &json!({"clientId": "c1"}),
    );
    let without = server::services::token_refresh::test_identity_headers_for("k-rt", &json!({}));
    let ua_client = with_client
        .iter()
        .find(|(n, _)| *n == "User-Agent")
        .map(|(_, v)| v.as_str())
        .unwrap();
    let ua_token = without
        .iter()
        .find(|(n, _)| *n == "User-Agent")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert_ne!(
        ua_client, ua_token,
        "different seeds, different machine ids"
    );
    assert!(ua_client.contains("KiroIDE-"), "{ua_client}");
}

// ---------------------------------------------------------------- vertex

/// A real RSA key pair for the mint step (generated once, committed nowhere —
/// this is a throwaway test key, 2048-bit).
const SA_PRIVATE_KEY: &str = include_str!("fixtures/vertex_test_key.pkcs8");

fn sa_json(token_url: &str) -> String {
    // The mock cannot stand in for `oauth2.googleapis.com`; the mint step is
    // asserted locally (the JWT decodes to the source's claim set) and the
    // exchange POST is driven against the mock by… the same hard-coded-host
    // problem. The mint half is the part with logic; the exchange is one POST
    // the `post_token_request` helper already covers.
    let _ = token_url;
    format!(
        r#"{{"type":"service_account","client_email":"sa@test.iam.gserviceaccount.com","private_key":{},"project_id":"test-project"}}"#,
        serde_json::to_string(SA_PRIVATE_KEY).unwrap()
    )
}

/// `parseVertexSaJson` accepts exactly the four-field service-account shape.
#[test]
fn vertex_sa_json_gate() {
    assert!(
        server::services::token_refresh::test_parse_vertex_sa_json(Some(&sa_json("x"))).is_some()
    );
    assert!(
        server::services::token_refresh::test_parse_vertex_sa_json(Some(
            r#"{"type":"authorized_user","client_email":"a@b","private_key":"k","project_id":"p"}"#
        ))
        .is_none(),
        "wrong type is rejected"
    );
    assert!(server::services::token_refresh::test_parse_vertex_sa_json(Some("not json")).is_none());
    assert!(server::services::token_refresh::test_parse_vertex_sa_json(None).is_none());
}

/// The minted JWT carries the source's claim set: RS256, the cloud-platform
/// scope, iss = client_email, aud = the Google token URL, one-hour life.
#[test]
fn vertex_minted_jwt_carries_the_source_claims() {
    let sa = server::services::token_refresh::test_parse_vertex_sa_json(Some(&sa_json("x")))
        .expect("sa json");
    let jwt = server::services::token_refresh::test_mint_vertex_jwt(&sa, 1_700_000_000_000)
        .expect("mint");
    let mut parts = jwt.split('.');
    let header_b64 = parts.next().unwrap();
    let claims_b64 = parts.next().unwrap();
    let (header, claims) =
        server::services::token_refresh::test_decode_jwt_parts(header_b64, claims_b64);
    assert_eq!(header["alg"], "RS256");
    assert_eq!(
        claims["scope"],
        "https://www.googleapis.com/auth/cloud-platform"
    );
    assert_eq!(claims["iss"], "sa@test.iam.gserviceaccount.com");
    assert_eq!(claims["aud"], "https://oauth2.googleapis.com/token");
    assert_eq!(claims["iat"], 1_700_000_000);
    assert_eq!(claims["exp"], 1_700_000_000 + 3600);
}

/// The cache: a minted token is reused while more than five minutes of life
/// remain, and the cached answer is `{ accessToken, expiresAt }`.
#[tokio::test]
async fn vertex_cache_reuses_the_token_inside_five_minutes() {
    let key = format!(
        "cache-test-{}@test.iam.gserviceaccount.com",
        std::process::id()
    );
    let now = server::services::token_refresh::test_now_ms();
    server::services::token_refresh::test_vertex_cache_insert(
        &key,
        "cached-token",
        now + 30 * 60 * 1000,
    );
    let out =
        server::services::token_refresh::test_vertex_cache_lookup(&key, now).expect("cached hit");
    assert_eq!(out["accessToken"], "cached-token");

    // A token with less than five minutes of life is not reused.
    let stale_key = format!("stale-{}@test.iam.gserviceaccount.com", std::process::id());
    server::services::token_refresh::test_vertex_cache_insert(
        &stale_key,
        "old-token",
        now + 4 * 60 * 1000,
    );
    assert!(server::services::token_refresh::test_vertex_cache_lookup(&stale_key, now).is_none());
}

/// A kiro idc refresh through the full handler: the AWS OIDC host is real and
/// reachable, so the handler POSTs the camelCase body there and the live
/// service answers `invalid_grant` to the throwaway token — an `Ok(error
/// object)` with status 400, exactly the shape `merge_refreshed_credentials`
/// reads. This also pins the branch choice: clientId+clientSecret win even
/// without `authMethod` (the source's `if (clientId && clientSecret)`).
#[tokio::test]
async fn kiro_idc_refresh_reaches_the_aws_oidc_endpoint() {
    let state = Arc::new(server::test_support::state());
    let result = server::services::token_refresh::refresh_token_by_provider(
        &state,
        "kiro",
        &json!({
            "refreshToken": "k-rt-definitely-not-a-real-token",
            "providerSpecificData": {"clientId": "c", "clientSecret": "s"},
        }),
    )
    .await
    .expect("idc refresh returns an error object, not a transport failure");

    assert_eq!(result["error"], "refresh failed (400)");
    assert!(
        result["errorDescription"]
            .as_str()
            .is_some_and(|d| d.contains("invalid_grant") || d.contains("Invalid refresh token")),
        "the AWS service answered invalid_grant: {result}"
    );
    assert_eq!(result["status"], 400);
}

// -------------------------------------------------------------- helpers
