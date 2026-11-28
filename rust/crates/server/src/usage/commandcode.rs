//! `open-sse/services/usage/commandcode.js` — the three-hop fan-out:
//! `whoami` → (`credits` ‖ `subscriptions`), shaped by
//! [`usage_report_core::commandcode_quota::commandcode_usage_envelope`].

use std::sync::Arc;

use serde_json::Value;

use crate::state::AppState;
use usage_report_core::commandcode_quota::{commandcode_usage_envelope, qs};

use super::{credential, fetch, registry_headers, RequestSpec};

/// The vendor base, overridable exactly as the source allows.
fn base() -> String {
    match std::env::var("COMMAND_CODE_API_BASE_URL") {
        Ok(value) if !value.trim().is_empty() => value.trim().trim_end_matches('/').to_string(),
        _ => "https://api.commandcode.ai".to_string(),
    }
}

/// `buildCommandCodeHeaders({apiKey, accept})`.
///
/// `x-project-slug` is `slugify(process.cwd())` and `x-session-id` a fresh
/// uuid; both are identity decoration for the CLI mirror, so the server's own
/// working directory and a random id stand in.
fn build_headers(api_key: &str) -> RequestSpec<'static> {
    let mut spec = RequestSpec {
        ..Default::default()
    };
    spec = spec.header("Content-Type", "application/json");
    for (name, value) in registry_headers("commandcode") {
        if name.eq_ignore_ascii_case("content-type") || name.eq_ignore_ascii_case("authorization") {
            continue;
        }
        spec = spec.header(name, value);
    }
    spec = spec
        .header("x-project-slug", slugify_path(&current_working_dir()))
        .header("x-session-id", db_repos::new_id())
        .bearer(api_key)
        .header("Accept", "application/json");
    spec
}

fn current_working_dir() -> String {
    std::env::current_dir()
        .ok()
        .and_then(|path| path.to_str().map(str::to_string))
        .unwrap_or_default()
}

/// `slugifyPath(value)` — `@sindresorhus/slugify` defaults, the subset the
/// command-code CLI actually exercises on a filesystem path.
fn slugify_path(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last_dash = false;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

/// `getCommandCodeUsage(apiKey, proxyOptions)`.
pub async fn get_commandcode_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(api_key) = credential(connection, "apiKey") else {
        return serde_json::json!({
            "message": "Command Code API key not available. Add a key to view usage."
        });
    };
    let base = base();
    let whoami_url = format!(
        "{base}{}",
        qs(
            "/alpha/whoami",
            &[("limits", Some(&serde_json::json!("1")))]
        )
    );
    let Some(whoami) = fetch(
        state,
        proxy,
        RequestSpec {
            url: whoami_url,
            ..build_headers(api_key)
        },
    )
    .await
    else {
        return serde_json::json!({
            "message": "Command Code error: network error"
        });
    };

    // The envelope needs the three replies; when `whoami` already failed, later
    // hops are pointless and the source returns before them.
    let org_id = whoami
        .body
        .as_ref()
        .and_then(|body| body.pointer("/org/id"))
        .cloned()
        .unwrap_or(Value::Null);
    let (credits, subs) = if whoami.ok && (whoami.status != 401 && whoami.status != 403) {
        let credits_url = format!(
            "{base}{}",
            qs("/alpha/billing/credits", &[("orgId", Some(&org_id))])
        );
        let subs_url = format!(
            "{base}{}",
            qs("/alpha/billing/subscriptions", &[("orgId", Some(&org_id))])
        );
        let credits = fetch(
            state,
            proxy,
            RequestSpec {
                url: credits_url,
                ..build_headers(api_key)
            },
        )
        .await;
        let subs = fetch(
            state,
            proxy,
            RequestSpec {
                url: subs_url,
                ..build_headers(api_key)
            },
        )
        .await;
        (credits, subs)
    } else {
        (None, None)
    };

    let empty = usage_report_core::Fetched::default();
    let credits_view = credits
        .as_ref()
        .map(|f| usage_report_core::Fetched {
            ok: f.ok,
            status: f.status,
            json: f.body.as_ref(),
        })
        .unwrap_or(empty);
    let subs_view = subs
        .as_ref()
        .map(|f| usage_report_core::Fetched {
            ok: f.ok,
            status: f.status,
            json: f.body.as_ref(),
        })
        .unwrap_or(empty);
    commandcode_usage_envelope(
        Some(api_key),
        usage_report_core::Fetched {
            ok: whoami.ok,
            status: whoami.status,
            json: whoami.body.as_ref(),
        },
        credits_view,
        subs_view,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_matches_the_source_shape() {
        assert_eq!(slugify_path("/home/u/My Project"), "home-u-my-project");
        assert_eq!(slugify_path("C:\\Users\\x"), "c-users-x");
        assert_eq!(slugify_path("---"), "");
    }
}
