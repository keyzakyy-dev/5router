//! Route handlers ported from `src/app/api/**/route.js` (ADR-116).
//!
//! Each submodule mirrors one JS route file. Responses are compared against the
//! Node build and the route contracts in the prompt:
//! status codes, bodies, header names — not just "200 with JSON".
//!
//! # Rewrites
//!
//! `next.config.mjs` rewrites `/v1/*`, `/v1beta/*`, `/codex/*`, `/responses`,
//! `/systemone` onto `/api/*`. In Rust those are routes on the root `/v1` path
//! directly — there is no second hop — which yields the same external contract.

pub mod admin;
pub mod antigravity_image;
pub mod auth;
pub mod chat;
pub mod cli_tools;
pub mod codex_image;
pub mod combo_presets;
pub mod combo_run;
pub mod combos;
pub mod fetch;
pub mod fetch_route;

#[cfg(test)]
mod crud_tests;
pub mod gemini_v1beta;
pub mod health;
pub mod init;
pub mod keys;
pub mod locale;
pub mod media;
pub mod media_v1;
pub mod misc;
pub mod mitm;
pub mod models;
pub mod oauth;
pub mod oauth_auto_import;
pub mod oauth_extra;
pub mod oidc;
pub mod provider_nodes;
pub mod providers;
pub mod proxy_pools;
pub mod saml;
pub mod search;
pub mod services;
pub mod settings;
pub mod stt;
pub mod systemone;
pub mod translator;
pub mod tts;
pub mod tts_adapters;
pub mod usage;
pub mod usage_connection;
pub mod v1;
pub mod video_adapters;
pub mod video_executor;
pub mod videos;
pub mod xiaomi_mimo;

use axum::Router;

use crate::state::AppState;

/// Routes that need no auth beyond the guard's public allow-list.
pub fn public_router(state: std::sync::Arc<AppState>) -> Router<std::sync::Arc<AppState>> {
    Router::new()
        .merge(health::router())
        .merge(init::router())
        .merge(locale::router())
        .merge(auth::router())
        .merge(oidc::router())
        .merge(cli_tools::router(state))
        .merge(cli_tools::codex_profiles_router())
        .merge(cli_tools::hermes_profiles_router())
        .merge(cli_tools::cowork_router())
        .merge(media::router())
        .merge(mitm::router())
        .merge(media_v1::router())
        .merge(admin::router())
        .merge(saml::router())
        .merge(oauth::flow_router())
        .merge(oauth::import_router())
        .merge(oauth_extra::import_router())
        .merge(oauth_extra::login_router())
        .merge(translator::router())
        .merge(translator::logs_router())
        .merge(settings::router())
        .merge(combos::router())
        .merge(combo_presets::router())
        .merge(keys::router())
        .merge(chat::router())
        .merge(v1::router())
        .merge(systemone::router())
        .merge(videos::router())
        .merge(gemini_v1beta::router())
        .merge(models::models_router())
        .merge(models::alias_router())
        .merge(models::disabled_router())
        .merge(misc::settings_router())
        .merge(misc::pricing_router())
        .merge(misc::tags_router())
        .merge(misc::version_router())
        .merge(providers::router())
        .merge(providers::client_router())
        .merge(providers::validate_router())
        .merge(providers::test_batch_router())
        .merge(providers::web_login_router())
        .merge(providers::kilo_router())
        .merge(providers::suggested_router())
        .merge(providers::detail_router())
        .merge(provider_nodes::router())
        .merge(provider_nodes::validate_router())
        .merge(proxy_pools::router())
        .merge(proxy_pools::deploy())
        .merge(usage::router())
        .merge(usage::stream_router())
        .merge(usage_connection::router())
        .merge(services::headroom_router())
        .merge(services::pxpipe_router())
        .merge(services::tunnel_router())
        .merge(services::mcp_router())
        .merge(xiaomi_mimo::takeover_router())
}
