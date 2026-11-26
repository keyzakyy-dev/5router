//! Port of `src/lib/dataDir.js`.
//!
//! The filesystem half of the source (`mkdirSync`, writability probing) is not
//! reproduced: **this function resolves, it does not create** (ADR-045). The
//! pure part — which directory gets chosen — is exactly what the callers and
//! crosscheck need, and a resolver that does not touch the disk cannot corrupt
//! a real `~/.9router` when it is run in a test.

/// Which platform's path rules apply. Passed in rather than read from
/// `cfg!(windows)` so the Windows branch can be exercised on Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Other,
}

/// Inputs `getDataDir()` reads from the environment and the OS.
#[derive(Debug, Clone, Copy)]
pub struct DataDirEnv<'a> {
    pub data_dir: Option<&'a str>,
    pub platform: Platform,
    /// `%APPDATA%` (Windows only).
    pub appdata: Option<&'a str>,
    /// The user's home directory (`os.homedir()`).
    pub home: &'a str,
}

/// The source's `warn(...)` calls, returned instead of printed so the caller
/// decides where warnings go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataDirWarning {
    UnixPathOnWindows,
    NotWritable,
}

/// What `getDataDir()` returned, plus the reason its configured value was
/// rejected (`None` when it was used or absent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDir {
    pub path: String,
    pub warning: Option<DataDirWarning>,
}

const APP_NAME: &str = "9router";

/// `defaultDir()` — `%APPDATA%\9router`, else `<home>\AppData\Roaming\9router`
/// on Windows; `<home>/.9router` elsewhere.
pub fn default_dir(env: DataDirEnv<'_>) -> String {
    if env.platform == Platform::Windows {
        return match env.appdata {
            // `process.env.APPDATA || path.join(os.homedir(), "AppData", "Roaming")`
            Some(appdata) if !appdata.is_empty() => join(appdata, APP_NAME),
            _ => join(&join(&join(env.home, "AppData"), "Roaming"), APP_NAME),
        };
    }
    join(env.home, &format!(".{APP_NAME}"))
}

/// `getDataDir()`, minus the `mkdirSync` side effect.
///
/// Differences from the source, deliberate and listed in ADR-045:
///
/// * The `try { mkdirSync } catch (EACCES/EPERM)` branch exists only to prove
///   the directory is writable. A resolver cannot know that without creating
///   it, so the caller passes `configured_writable`; `false` reproduces the
///   `EPERM` branch (`warning = NotWritable`, falls back to the default).
/// * A non-`EACCES`/`EPERM` throw propagates in the source. Here it is reported
///   as `Err(())`; there is no error payload because the only thing the caller
///   can do is abort.
pub fn resolve_data_dir(
    env: DataDirEnv<'_>,
    configured_writable: bool,
) -> Result<DataDir, DataDirError> {
    // `if (!configured) return defaultDir()` — the empty string counts as unset.
    let Some(configured) = env.data_dir.filter(|s| !s.is_empty()) else {
        return Ok(DataDir {
            path: default_dir(env),
            warning: None,
        });
    };

    // `if (process.platform === "win32" && /^\//.test(configured))`
    if env.platform == Platform::Windows && configured.starts_with('/') {
        return Ok(DataDir {
            path: default_dir(env),
            warning: Some(DataDirWarning::UnixPathOnWindows),
        });
    }

    if !configured_writable {
        return Ok(DataDir {
            path: default_dir(env),
            warning: Some(DataDirWarning::NotWritable),
        });
    }

    Ok(DataDir {
        path: configured.to_string(),
        warning: None,
    })
}

/// A throw from `mkdirSync` that is neither `EACCES` nor `EPERM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataDirError;

/// `path.join(a, b)` for the segment shapes here. `join` normalises `.`/`..`
/// and duplicate separators in Node; callers pass literal names and an
/// already-resolved home, so the plain concatenation below is what those
/// inputs produce.
pub(crate) fn join(a: &str, b: &str) -> String {
    if a.ends_with('/') || a.ends_with('\\') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(data_dir: Option<&'a str>, platform: Platform, home: &'a str) -> DataDirEnv<'a> {
        DataDirEnv {
            data_dir,
            platform,
            appdata: None,
            home,
        }
    }

    #[test]
    fn unset_falls_back_to_the_home_default() {
        let d = resolve_data_dir(env(None, Platform::Other, "/home/u"), true).unwrap();
        assert_eq!(d.path, "/home/u/.9router");
        assert_eq!(d.warning, None);
    }

    #[test]
    fn configured_only_wins_when_writable() {
        let d = resolve_data_dir(env(Some("/srv/9r"), Platform::Other, "/home/u"), true).unwrap();
        assert_eq!(d.path, "/srv/9r");
        assert_eq!(d.warning, None);

        let d = resolve_data_dir(env(Some("/srv/9r"), Platform::Other, "/home/u"), false).unwrap();
        assert_eq!(d.path, "/home/u/.9router");
        assert_eq!(d.warning, Some(DataDirWarning::NotWritable));
    }

    #[test]
    fn windows_ignores_a_unix_absolute_path() {
        let d = resolve_data_dir(
            env(Some("/var/lib/9r"), Platform::Windows, "C:/Users/u"),
            true,
        )
        .unwrap();
        assert_eq!(d.path, "C:/Users/u/AppData/Roaming/9router");
        assert_eq!(d.warning, Some(DataDirWarning::UnixPathOnWindows));
    }

    #[test]
    fn windows_keeps_a_windows_path() {
        let d =
            resolve_data_dir(env(Some("D:/data"), Platform::Windows, "C:/Users/u"), true).unwrap();
        assert_eq!(d.path, "D:/data");
        assert_eq!(d.warning, None);
    }

    #[test]
    fn windows_appdata_wins_over_home() {
        let d = DataDirEnv {
            data_dir: None,
            platform: Platform::Windows,
            appdata: Some("C:/Users/u/AppData/Roaming"),
            home: "C:/Users/u",
        };
        assert_eq!(default_dir(d), "C:/Users/u/AppData/Roaming/9router");
    }

    #[test]
    fn empty_appdata_falls_back_to_home() {
        let d = DataDirEnv {
            data_dir: None,
            platform: Platform::Windows,
            appdata: Some(""),
            home: "C:/Users/u",
        };
        assert_eq!(default_dir(d), "C:/Users/u/AppData/Roaming/9router");
    }

    #[test]
    fn unix_check_is_anchored_at_the_start() {
        // `/^\//` — `C:/\x` does not match, so a Windows path is accepted.
        let d = resolve_data_dir(env(Some("C:/x"), Platform::Windows, "C:/Users/u"), true).unwrap();
        assert_eq!(d.path, "C:/x");
    }
}
