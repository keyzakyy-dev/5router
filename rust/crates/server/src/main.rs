//! The Rust front door binary (ADR-115).
//!
//! Boot order, mirroring `driver.js` → `runMigrationOnce` → `getAdapter` and the
//! `custom-server.js` wrapper:
//!
//! 1. resolve config from the environment (bind, `DATA_DIR`, JWT secret);
//! 2. create the directories and open the SQLite file, applying the PRAGMA set;
//! 3. run the migration once (schema creation/sync, legacy import, safety backup);
//! 4. generate the per-process peer token and build the machine-id store;
//! 5. bind. The address is **loopback unless `HOSTNAME` says otherwise** — see
//!    `config.rs` for why that is a deliberate, safe divergence from the JS
//!    launcher's `0.0.0.0` default;
//! 6. serve with `ConnectInfo<SocketAddr>` so the guard can read the true peer.
//!
//! Shutdown checkpoints the WAL and closes the DB so no `-wal`/`-shm` is left
//! behind, matching `gracefulClose()` in `betterSqliteAdapter.js`.

use std::net::SocketAddr;
use std::sync::Arc;

use auth_core::PeerToken;
use db_sqlite::migrate::{run_migration_once, MigrationEnv};
use db_sqlite::Database;
use identity::MachineIdStore;
use server::config::RuntimeConfig;
use server::state::AppState;

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("[5router] fatal: {e}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    // `5router show` / `5router connect` are local, server-less subcommands.
    if let Some(code) = run_cli_subcommand() {
        std::process::exit(code);
    }

    let config = RuntimeConfig::from_env_lookup(|k| std::env::var(k).ok())?;

    // Directories and the DB file — `ensureDirs()` + `DATA_FILE`.
    let paths = db_core::paths::db_paths(&config.data_dir);
    for dir in db_core::paths::dirs_to_ensure(&paths) {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {dir}: {e}"))?;
    }

    let db = Database::open(&paths.data_file).map_err(|e| e.to_string())?;

    // Migration once, on boot — same contract as `runMigrationOnce(adapter)`.
    let app_version = package_version();
    let now_iso = now_iso();
    let now_slug = db_sqlite::timestamp_slug(chrono::Local::now());
    let env = MigrationEnv {
        data_dir: std::path::Path::new(&paths.data_dir),
        db_dir: std::path::Path::new(&paths.db_dir),
        backups_dir: std::path::Path::new(&paths.backups_dir),
        legacy_main: std::path::Path::new(&paths.legacy_main),
        legacy_usage: std::path::Path::new(&paths.legacy_usage),
        legacy_disabled: std::path::Path::new(&paths.legacy_disabled),
        legacy_details: std::path::Path::new(&paths.legacy_details),
        app_version: &app_version,
        now_iso: &now_iso,
        now_slug: &now_slug,
    };
    match run_migration_once(&db, &env) {
        Ok(db_sqlite::migrate::MigrationOutcome::Aborted { table, .. }) => {
            // Legacy import aborted: keep running on an empty DB, as the source
            // does, so the user is not locked out and the next boot retries.
            eprintln!("[5router] legacy import aborted for {table}; keeping data.sqlite as-is");
        }
        Ok(outcome) => eprintln!("[5router] db ready ({outcome:?})"),
        Err(e) => return Err(format!("migration: {e}")),
    }

    let db = Arc::new(db);
    let machine = MachineIdStore::new(config.data_dir.clone());
    let mut state = AppState::new(db.clone(), PeerToken::generate(), config.clone(), machine);
    // Track B: serve the built SPA when this host has one. Resolved once at
    // boot; a checkout without `web/dist` keeps API-only behaviour.
    state.spa = server::spa::Spa::from_env(|k| std::env::var(k).ok());
    match state.spa.as_ref() {
        Some(spa) => eprintln!("[5router] serving SPA from {}", spa.root_display()),
        None => eprintln!("[5router] no built SPA (set FIVEROUTER_WEB_DIST); pages will 404"),
    }
    let state = Arc::new(state);

    let addr = config.bind.socket_addr()?;
    if config.bind.is_network_exposed() {
        eprintln!(
            "[5router] ⚠ network-exposed: listening on {addr} (HOSTNAME={}). \
             LOCAL_ONLY routes stay protected by the guard.",
            config.bind.host
        );
    } else {
        eprintln!("[5router] listening on http://{addr}");
    }

    // Background schedulers (ADR-144). Both take a `Weak` so a shutdown that
    // drops `state` stops them at the next tick instead of holding the DB.
    let scheduler_state = Arc::downgrade(&state);
    let watchdog_state = Arc::downgrade(&state);
    let shutdown_state = Arc::downgrade(&state);
    let details_state = Arc::downgrade(&state);
    let background = server::services::scheduler::background_token_refresh(scheduler_state);
    let watchdog = server::services::scheduler::tunnel_watchdog(watchdog_state);
    let details_flush = server::services::scheduler::request_details_flush(details_state);
    eprintln!(
        "[5router] schedulers: token-refresh={} watchdog={} details-flush={}",
        background.is_some(),
        watchdog.is_some(),
        details_flush.is_some()
    );

    let app = server::app::router(state);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;
    let actual = listener.local_addr().map_err(|e| e.to_string())?;
    eprintln!("[5router] bound {actual}");

    let shutdown = async move {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        #[cfg(unix)]
        let term = async {
            use tokio::signal::unix::{signal, SignalKind};
            if let Ok(mut s) = signal(SignalKind::terminate()) {
                s.recv().await;
            }
        };
        #[cfg(not(unix))]
        let term = std::future::pending::<()>();
        tokio::select! {
            _ = ctrl_c => {}
            _ = term => {}
        }
        eprintln!("[5router] shutting down");
        if let Some(handle) = background {
            handle.abort();
        }
        if let Some(handle) = watchdog {
            handle.abort();
        }
        if let Some(handle) = details_flush {
            handle.abort();
        }
        // `_shutdownHandler` in `requestDetailsRepo.js`: drain whatever the
        // buffer still holds before the DB closes.
        if let Some(state) = shutdown_state.upgrade() {
            server::services::usage_log::flush_details(&state);
        }
    };

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
    .map_err(|e| e.to_string())?;

    // Graceful DB close: checkpoint + drop, so `-wal`/`-shm` are gone.
    let close = Arc::try_unwrap(db).map(|d| d.close());
    match close {
        Ok(Ok(())) => {}
        Ok(Err(e)) => eprintln!("[5router] db close: {e}"),
        Err(_) => eprintln!("[5router] db still shared at shutdown; WAL not truncated"),
    }
    Ok(())
}

/// Dispatch the local subcommands. `None` means "start the server".
///
/// Only `show` is handled here: `connect` writes another tool's config files,
/// which the dashboard route already does (`/api/cli-tools/<tool>-settings`) —
/// the CLI form is the same writer with a different argument parser, and the
/// parsers live in the launcher package.
fn run_cli_subcommand() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("show") => {
            let rest: Vec<String> = args[1..].to_vec();
            if rest.iter().any(|a| a == "-h" || a == "--help") {
                println!("Usage: 5router show [tool…] [--json]");
                return Some(0);
            }
            let json = rest.iter().any(|a| a == "--json");
            let ids: Vec<String> = rest
                .iter()
                .filter(|a| !a.starts_with('-') && a.as_str() != "--tools")
                .flat_map(|a| a.split(',').map(str::to_string).collect::<Vec<_>>())
                .filter(|s| !s.is_empty())
                .collect();
            if json {
                let value = serde_json::Value::Array(server::cli::show_json(&ids));
                println!(
                    "{}",
                    serde_json::to_string_pretty(&value).unwrap_or_default()
                );
                Some(0)
            } else {
                let mut out = std::io::stdout();
                Some(server::cli::show(&ids, &mut out))
            }
        }
        Some("--version") | Some("-v") => {
            println!("{}", package_version());
            Some(0)
        }
        Some("--help") | Some("-h") => {
            println!(
                "Usage: 5router [options]\n\nCommands:\n  show [tool…]   Show each CLI tool's 5router config"
            );
            Some(0)
        }
        _ => None,
    }
}

/// `getAppVersion()` — `package.json` `version` read relative to the binary's CWD
/// at runtime; the binary is shipped beside it. Falls back to `0.0.0` as the
/// source does when the file is missing.
fn package_version() -> String {
    let path = std::env::current_dir().map(|d| d.join("package.json"));
    let Ok(path) = path else {
        return "0.0.0".to_string();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return "0.0.0".to_string();
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("version").and_then(|v| v.as_str()).map(String::from))
        .unwrap_or_else(|| "0.0.0".to_string())
}

fn now_iso() -> String {
    let now = chrono::Utc::now();
    now.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}
