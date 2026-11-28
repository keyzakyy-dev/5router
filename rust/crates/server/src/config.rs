//! Runtime configuration for the Rust front door (ADR-115).
//!
//! # Bind address — the safety decision
//!
//! The prompt locks the transition default to `127.0.0.1`: the Rust server binds
//! loopback unless `HOSTNAME` is set explicitly **and** to a non-loopback value.
//! This is a deliberate divergence from the JS `cli/cli.js`, whose `DEFAULT_HOST`
//! is `0.0.0.0` and which prints a "Network-exposed" warning. Measured on the
//! Node build, `next start` ignores `HOSTNAME=127.0.0.1` entirely and listens on
//! `*:PORT` (MIGRATION_PLAN §Fase 3), so the old default exposed the dashboard to
//! the LAN no matter what the operator asked for. Binding loopback by default
//! closes that hole; `LOCAL_ONLY` middleware stays as the second layer, not a
//! replacement.
//!
//! `HOSTNAME` is read at boot because it is how the launcher and Docker images
//! express "listen on all interfaces". An empty value counts as unset.

use std::net::{IpAddr, SocketAddr};

/// The default bind address while the Rust front door is in transition.
pub const DEFAULT_BIND: &str = "127.0.0.1";
/// The rebrand's default port. Deliberately **not** `20128`: that is the stock
/// 9Router launcher's port, and the two must be able to run side by side.
/// `PORT` still overrides this at runtime.
pub const DEFAULT_PORT: u16 = 60606;
/// The product version reported when `APP_VERSION` is unset.
///
/// Kept as a literal rather than `CARGO_PKG_VERSION` (the workspace crate
/// version, `0.1.0`): `package.json` is the product version's source of truth,
/// and this mirrors it for builds that ship without the file.
pub const DEFAULT_APP_VERSION: &str = "0.1.0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindConfig {
    pub host: String,
    pub port: u16,
    /// True when the address was chosen explicitly by `HOSTNAME` (or `--host`),
    /// as opposed to the loopback default. Used only for the startup warning.
    pub explicit: bool,
}

impl BindConfig {
    /// Resolve from the values the launcher passes.
    ///
    /// `HOSTNAME` set to anything → use it. Unset/empty → `127.0.0.1`.
    /// An unparsable `HOSTNAME` is a hard error: silently falling back to a
    /// different address than the operator typed is how an exposed box happens.
    pub fn resolve(hostname: Option<&str>, port: Option<u16>) -> Result<Self, String> {
        let port = port.unwrap_or(DEFAULT_PORT);
        let hostname = hostname.map(str::trim).filter(|h| !h.is_empty());
        let (host, explicit) = match hostname {
            Some(h) => (h.to_string(), true),
            None => (DEFAULT_BIND.to_string(), false),
        };
        // Validate eagerly: `0.0.0.0`, `::`, or a literal IP, or `localhost`.
        if host == "localhost" {
            return Ok(BindConfig {
                host,
                port,
                explicit,
            });
        }
        host.parse::<IpAddr>()
            .map_err(|_| format!("HOSTNAME is not an IP address or \"localhost\": {host:?}"))?;
        Ok(BindConfig {
            host,
            port,
            explicit,
        })
    }

    pub fn socket_addr(&self) -> Result<SocketAddr, String> {
        if self.host == "localhost" {
            return Ok(SocketAddr::from(([127, 0, 0, 1], self.port)));
        }
        let ip: IpAddr = self
            .host
            .parse()
            .map_err(|_| format!("bad host {}", self.host))?;
        Ok(SocketAddr::new(ip, self.port))
    }

    /// Whether this address is reachable from off-host.
    pub fn is_network_exposed(&self) -> bool {
        match self.host.as_str() {
            "localhost" => false,
            _ => match self.host.parse::<IpAddr>() {
                Ok(ip) => !ip.is_loopback(),
                Err(_) => true,
            },
        }
    }
}

/// Environment read once at boot (R19): the values the JS reads per process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeConfig {
    /// `require('../../package.json').version` — surfaced by `/api/version` and
    /// the executor's `User-Agent`.
    pub app_version: String,
    pub bind: BindConfig,
    /// `DATA_DIR` (default resolved by `db_core::data_dir`).
    pub data_dir: String,
    /// `JWT_SECRET`/`jwt-secret` file contents.
    pub jwt_secret: String,
    /// `INITIAL_PASSWORD` (default `123456`).
    pub initial_password: String,
    /// `AUTH_COOKIE_SECURE === "true"`.
    pub force_secure_cookie: bool,
    /// `TRUST_PROXY === "true"`.
    pub trust_proxy: bool,
    /// `NODE_ENV`-equivalent is not applicable; kept for logging parity only.
    pub debug: bool,
}

impl RuntimeConfig {
    pub fn from_env_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let bind = BindConfig::resolve(
            get("HOSTNAME").as_deref(),
            get("PORT").and_then(|p| p.parse::<u16>().ok()),
        )?;
        let home = get("HOME").unwrap_or_else(|| "/".to_string());
        let configured = get("DATA_DIR");
        let configured_writable = configured
            .as_deref()
            .filter(|d| !d.is_empty())
            .map(|d| {
                std::fs::create_dir_all(d).is_ok()
                    && std::fs::metadata(d)
                        .map(|m| !m.permissions().readonly())
                        .unwrap_or(false)
            })
            .unwrap_or(false);
        let data_dir = db_core::data_dir::resolve_data_dir(
            db_core::data_dir::DataDirEnv {
                data_dir: configured.as_deref(),
                platform: if cfg!(windows) {
                    db_core::data_dir::Platform::Windows
                } else {
                    db_core::data_dir::Platform::Other
                },
                appdata: get("APPDATA").as_deref(),
                home: &home,
                // 5Router keeps its own store: `~/.5router`, never the stock
                // `~/.9router` (which stays purely the original's).
                app_name: Some(db_core::data_dir::REBRAND_APP_NAME),
            },
            configured_writable,
        )
        .map_err(|_| "DATA_DIR could not be resolved".to_string())?
        .path;
        let jwt_secret = identity::load_jwt_secret(&data_dir);
        let initial_password = get("INITIAL_PASSWORD")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| auth_core::DEFAULT_PASSWORD.to_string());
        let force_secure_cookie = get("AUTH_COOKIE_SECURE").as_deref() == Some("true");
        let trust_proxy = get("TRUST_PROXY").as_deref() == Some("true");
        Ok(RuntimeConfig {
            app_version: std::env::var("APP_VERSION")
                .unwrap_or_else(|_| DEFAULT_APP_VERSION.into()),
            bind,
            data_dir,
            jwt_secret,
            initial_password,
            force_secure_cookie,
            trust_proxy,
            debug: get("DEBUG").is_some(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_hostname_is_loopback_not_all_interfaces() {
        let b = BindConfig::resolve(None, None).unwrap();
        assert_eq!(b.host, "127.0.0.1");
        assert!(!b.is_network_exposed());
        assert!(!b.explicit);
        assert_eq!(b.port, DEFAULT_PORT);
    }

    #[test]
    fn empty_hostname_is_treated_as_unset() {
        assert_eq!(
            BindConfig::resolve(Some("  "), None).unwrap().host,
            "127.0.0.1"
        );
    }

    #[test]
    fn explicit_all_interfaces_is_honoured_but_flagged() {
        let b = BindConfig::resolve(Some("0.0.0.0"), Some(8080)).unwrap();
        assert_eq!(b.host, "0.0.0.0");
        assert!(b.is_network_exposed());
        assert!(b.explicit);
        assert_eq!(b.port, 8080);
    }

    #[test]
    fn explicit_loopback_is_not_exposed() {
        assert!(!BindConfig::resolve(Some("127.0.0.1"), None)
            .unwrap()
            .is_network_exposed());
        assert!(!BindConfig::resolve(Some("::1"), None)
            .unwrap()
            .is_network_exposed());
    }

    #[test]
    fn unparsable_hostname_is_an_error() {
        assert!(BindConfig::resolve(Some("not-an-ip"), None).is_err());
    }

    #[test]
    fn socket_addr_matches_host() {
        let b = BindConfig::resolve(Some("0.0.0.0"), Some(20128)).unwrap();
        assert_eq!(b.socket_addr().unwrap().to_string(), "0.0.0.0:20128");
    }
}
