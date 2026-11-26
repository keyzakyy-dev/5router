//! Port of `src/shared/utils/machineId.js`.
//!
//! The derived id ends up inside every API key, so the algorithm must match
//! byte-for-byte: sha256(raw + salt + extra) hex, first 16 chars.
//!
//! Skipped: `node-machine-id`'s platform probing is not ported (see
//! `raw_machine_id_fallback`); the persisted `$DATA_DIR/machine-id` file is the
//! authoritative source on any host that has run the Node build once.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const DEFAULT_MACHINE_ID_SALT: &str = "endpoint-proxy-salt";
pub const CLI_AUTH_SALT: &str = "9r-cli-auth";

pub struct MachineIdStore {
    data_dir: PathBuf,
    cached_raw: Option<String>,
    cached_cli_secret: Option<String>,
}

impl MachineIdStore {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            cached_raw: None,
            cached_cli_secret: None,
        }
    }

    fn machine_id_file(&self) -> PathBuf {
        self.data_dir.join("machine-id")
    }

    fn cli_secret_file(&self) -> PathBuf {
        self.data_dir.join("auth").join("cli-secret")
    }

    /// Reads `$DATA_DIR/machine-id`; if absent, falls back to a random UUID and
    /// persists it (mode 0600) exactly as the JS does.
    pub fn raw_machine_id(&mut self) -> String {
        if let Some(v) = &self.cached_raw {
            return v.clone();
        }
        if let Ok(s) = std::fs::read_to_string(self.machine_id_file()) {
            let s = s.trim().to_string();
            if !s.is_empty() {
                self.cached_raw = Some(s.clone());
                return s;
            }
        }
        let generated = uuid_v4();
        let _ = std::fs::create_dir_all(&self.data_dir);
        write_private(&self.machine_id_file(), &generated);
        self.cached_raw = Some(generated.clone());
        generated
    }

    fn cli_secret(&mut self) -> String {
        if let Some(v) = &self.cached_cli_secret {
            return v.clone();
        }
        if let Ok(s) = std::fs::read_to_string(self.cli_secret_file()) {
            let s = s.trim().to_string();
            if !s.is_empty() {
                self.cached_cli_secret = Some(s.clone());
                return s;
            }
        }
        let bytes: [u8; 32] = rand::random();
        let generated = hex::encode(bytes);
        let _ = std::fs::create_dir_all(self.data_dir.join("auth"));
        write_private(&self.cli_secret_file(), &generated);
        self.cached_cli_secret = Some(generated.clone());
        generated
    }

    /// `salt == None` → `$MACHINE_ID_SALT` → `'endpoint-proxy-salt'`.
    pub fn consistent_machine_id(&mut self, salt: Option<&str>) -> String {
        let salt_value = salt
            .map(str::to_string)
            .or_else(|| std::env::var("MACHINE_ID_SALT").ok())
            .unwrap_or_else(|| DEFAULT_MACHINE_ID_SALT.to_string());
        let raw = self.raw_machine_id();
        let extra = if salt_value == CLI_AUTH_SALT {
            self.cli_secret()
        } else {
            String::new()
        };
        let mut h = Sha256::new();
        h.update(raw.as_bytes());
        h.update(salt_value.as_bytes());
        h.update(extra.as_bytes());
        hex::encode(h.finalize())[..16].to_string()
    }
}

fn write_private(path: &Path, content: &str) {
    use std::io::Write;
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
        {
            let _ = f.write_all(content.as_bytes());
        }
    }
    #[cfg(not(unix))]
    {
        let _ = std::fs::write(path, content);
    }
}

/// Random uuid v4 in the canonical lowercase hex form.
fn uuid_v4() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("9r-mid-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn derivation_matches_node() {
        // node -e "const c=require('crypto');console.log(c.createHash('sha256').update('abc'+'endpoint-proxy-salt').digest('hex').substring(0,16))"
        let dir = tmpdir("derive");
        std::fs::write(dir.join("machine-id"), "abc\n").unwrap();
        let mut store = MachineIdStore::new(&dir);
        assert_eq!(
            store.consistent_machine_id(Some(DEFAULT_MACHINE_ID_SALT)),
            "904837e977f1fa6c"
        );
    }

    #[test]
    fn existing_file_is_authoritative() {
        let dir = tmpdir("persist");
        std::fs::write(dir.join("machine-id"), "fixed-raw-id").unwrap();
        let a = MachineIdStore::new(&dir).consistent_machine_id(None);
        let b = MachineIdStore::new(&dir).consistent_machine_id(None);
        assert_eq!(a, b);
        assert_eq!(a.len(), 16);
    }

    #[test]
    fn cli_salt_pulls_persisted_secret() {
        let dir = tmpdir("cli");
        std::fs::write(dir.join("machine-id"), "fixed-raw-id").unwrap();
        std::fs::create_dir_all(dir.join("auth")).unwrap();
        std::fs::write(dir.join("auth").join("cli-secret"), "deadbeef").unwrap();
        let with = MachineIdStore::new(&dir).consistent_machine_id(Some(CLI_AUTH_SALT));
        let without = MachineIdStore::new(&dir).consistent_machine_id(Some("other"));
        assert_ne!(with, without);
    }
}
