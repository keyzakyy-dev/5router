//! Port of the pure parts of `open-sse/config/*`.
//!
//! Env-dependent values are exposed as functions taking the raw environment
//! string, so tests never race on process globals (see ADR-008).

pub mod aws;
pub mod capabilities;
pub mod capabilities_generated;
pub mod capacity_adapter;
pub mod defaults;
pub mod embedding;
pub mod error_rules;
pub mod grok;
pub mod instructions;
pub mod kiro_client;
#[allow(clippy::all)]
pub mod literals_generated;
pub mod media;
pub mod model_info;
pub mod ollama_models;
pub mod patterns;
pub mod tables_generated;
pub mod tts;
pub mod vision;
pub mod web_login_config;

pub use aws::*;
pub use capabilities::*;
pub use capacity_adapter::*;
pub use defaults::*;
pub use embedding::*;
pub use error_rules::*;
pub use grok::*;
pub use instructions::*;
pub use kiro_client::*;
pub use media::*;
pub use model_info::*;
pub use ollama_models::*;
pub use patterns::*;
pub use tts::*;
pub use vision::*;
pub use web_login_config::*;
