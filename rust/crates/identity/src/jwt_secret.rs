//! Port of `loadJwtSecret` in `src/lib/auth/dashboardSession.js`.
//!
//! Order: `$JWT_SECRET` → `$DATA_DIR/jwt-secret` → generate 32 random bytes as
//! hex and persist (mode 0600). Node and Rust must produce/consume the same
//! file so a session cookie minted by one is accepted by the other.

use std::path::{Path, PathBuf};

fn write_private(path: &Path, content: &str) {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
        {
            let _ = f.write_all(content.as_bytes());
            return;
        }
    }
    let _ = std::fs::write(path, content);
}

pub fn load_jwt_secret(data_dir: impl Into<PathBuf>) -> String {
    let from_env = std::env::var("JWT_SECRET").ok().filter(|v| !v.is_empty());
    load_jwt_secret_with(from_env, data_dir)
}

/// Env-free core, so tests don't race on process globals.
pub fn load_jwt_secret_with(from_env: Option<String>, data_dir: impl Into<PathBuf>) -> String {
    if let Some(v) = from_env {
        return v;
    }
    let data_dir = data_dir.into();
    let file = data_dir.join("jwt-secret");
    if let Ok(s) = std::fs::read_to_string(&file) {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    let bytes: [u8; 32] = rand::random();
    let generated = hex::encode(bytes);
    let _ = std::fs::create_dir_all(&data_dir);
    write_private(&file, &generated);
    generated
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("9r-jwt-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn env_wins() {
        let dir = tmpdir("env");
        let s = load_jwt_secret_with(Some("from-env-0123456789".into()), &dir);
        assert_eq!(s, "from-env-0123456789");
        assert!(
            !dir.join("jwt-secret").exists(),
            "env must not write a file"
        );
    }

    #[test]
    fn file_is_reused_across_loads() {
        let dir = tmpdir("file");
        let a = load_jwt_secret_with(None, &dir);
        let b = load_jwt_secret_with(None, &dir);
        assert_eq!(a, b);
        assert_eq!(a.len(), 64, "32 random bytes hex-encoded");
        assert!(dir.join("jwt-secret").exists());
    }

    #[test]
    fn reads_file_written_by_node() {
        let dir = tmpdir("nodefile");
        std::fs::write(dir.join("jwt-secret"), "node-written-secret\n").unwrap();
        assert_eq!(load_jwt_secret_with(None, &dir), "node-written-secret");
    }
}
