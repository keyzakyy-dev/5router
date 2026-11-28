//! Shared test fixtures: an in-memory DB with the real schema, so route tests
//! exercise the same SQL the server does. Never touches `~/.9router`.

use std::sync::Arc;

use auth_core::PeerToken;
use db_sqlite::Database;
use identity::MachineIdStore;

use crate::config::{BindConfig, RuntimeConfig};
use crate::state::AppState;

fn test_config() -> RuntimeConfig {
    RuntimeConfig {
        app_version: "0.0.0-test".into(),
        bind: BindConfig::resolve(None, None).expect("loopback binds"),
        data_dir: ":memory:".into(),
        jwt_secret: "test-jwt-secret".into(),
        initial_password: "123456".into(),
        force_secure_cookie: false,
        trust_proxy: false,
        debug: false,
    }
}

/// A throwaway `DATA_DIR` per call, so state never touches the user's.
fn test_data_dir() -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("9r-server-test-{nanos}"))
}

/// A state whose DB has the full schema (via the `001-initial` migration) and
/// whose `DATA_DIR` is a throwaway temp directory.
pub fn state_with_db(db: Database) -> Arc<AppState> {
    Arc::new(AppState::new(
        Arc::new(db),
        PeerToken::from_env_value("test-peer-token"),
        test_config(),
        MachineIdStore::new(test_data_dir()),
    ))
}

/// A fresh in-memory DB with every table created.
pub fn fresh_db() -> Database {
    let db = Database::open_in_memory().expect("in-memory db");
    db_sqlite::migrate::migration_001_initial(&db).expect("initial schema");
    db
}

pub fn state() -> Arc<AppState> {
    state_with_db(fresh_db())
}

/// A throwaway SPA root holding only `index.html` — enough for the shell tests
/// that need a fallback but no assets. Unique per call so parallel tests never
/// share a directory.
pub fn spa_fixture() -> crate::spa::Spa {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("9r-spa-fixture-{nanos}"));
    std::fs::create_dir_all(dir.join("assets")).expect("spa fixture dir");
    std::fs::write(
        dir.join("index.html"),
        "<html><head></head><body></body></html>",
    )
    .expect("spa fixture index");
    crate::spa::Spa::new(dir)
}

/// A state whose SPA root is `spa`, so [`crate::spa::serve`] has something to
/// answer from.
pub fn state_with_spa(spa: crate::spa::Spa) -> Arc<AppState> {
    let mut state = AppState::new(
        Arc::new(fresh_db()),
        PeerToken::from_env_value("test-peer-token"),
        test_config(),
        MachineIdStore::new(test_data_dir()),
    );
    state.spa = Some(spa);
    Arc::new(state)
}
