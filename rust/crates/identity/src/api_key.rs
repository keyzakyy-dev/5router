//! Port of `src/shared/utils/apiKey.js`.
//!
//! Format: `sk-{machineId}-{keyId}-{crc8}`, crc8 = first 8 hex of
//! HMAC-SHA256(API_KEY_SECRET, machineId + keyId). Both secrets' defaults must
//! stay byte-identical or every existing user key becomes invalid.

use hmac::{Hmac, Mac};
use sha2::Sha256;

pub const DEFAULT_API_KEY_SECRET: &str = "endpoint-proxy-api-key-secret";

type HmacSha256 = Hmac<Sha256>;

fn secret() -> String {
    std::env::var("API_KEY_SECRET").unwrap_or_else(|_| DEFAULT_API_KEY_SECRET.to_string())
}

pub fn secret_with(value: &str) -> String {
    value.to_string()
}

pub fn crc8(api_key_secret: &str, machine_id: &str, key_id: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(api_key_secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(machine_id.as_bytes());
    mac.update(key_id.as_bytes());
    let out = hex::encode(mac.finalize().into_bytes());
    out[..8].to_string()
}

const KEY_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

pub fn generate_key_id(rng: &mut impl rand::Rng) -> String {
    (0..6)
        .map(|_| KEY_CHARS[rng.gen_range(0..KEY_CHARS.len())] as char)
        .collect()
}

pub struct GeneratedKey {
    pub key: String,
    pub key_id: String,
}

pub fn generate_api_key_with_machine(
    api_key_secret: &str,
    machine_id: &str,
    rng: &mut impl rand::Rng,
) -> GeneratedKey {
    let key_id = generate_key_id(rng);
    let crc = crc8(api_key_secret, machine_id, &key_id);
    GeneratedKey {
        key: format!("sk-{machine_id}-{key_id}-{crc}"),
        key_id,
    }
}

/// Convenience wrapper reading `API_KEY_SECRET` from the environment.
pub fn generate_api_key_with_machine_env(machine_id: &str) -> GeneratedKey {
    let s = secret();
    generate_api_key_with_machine(&s, machine_id, &mut rand::thread_rng())
}

#[derive(Debug, PartialEq, Eq)]
pub struct ParsedKey {
    pub machine_id: Option<String>,
    pub key_id: String,
    pub is_new_format: bool,
}

/// Port of `parseApiKey`. JS splits on `-` and requires exactly 4 or 2 parts;
/// the crc is recomputed with the process secret and compared verbatim.
pub fn parse_api_key(api_key_secret: &str, api_key: &str) -> Option<ParsedKey> {
    if !api_key.starts_with("sk-") {
        return None;
    }
    let parts: Vec<&str> = api_key.split('-').collect();
    match parts.len() {
        4 => {
            let (machine_id, key_id, crc) = (parts[1], parts[2], parts[3]);
            if crc != crc8(api_key_secret, machine_id, key_id) {
                return None;
            }
            Some(ParsedKey {
                machine_id: Some(machine_id.to_string()),
                key_id: key_id.to_string(),
                is_new_format: true,
            })
        }
        2 => Some(ParsedKey {
            machine_id: None,
            key_id: parts[1].to_string(),
            is_new_format: false,
        }),
        _ => None,
    }
}

pub fn verify_api_key_crc(api_key_secret: &str, api_key: &str) -> bool {
    parse_api_key(api_key_secret, api_key).is_some()
}

pub fn is_new_format_key(api_key_secret: &str, api_key: &str) -> bool {
    parse_api_key(api_key_secret, api_key)
        .map(|p| p.is_new_format)
        .unwrap_or(false)
}

/// Explicit-secret variant used by the cross-check tool (no env read).
pub fn generate_api_key_with_machine_env_for(
    api_key_secret: &str,
    machine_id: &str,
) -> GeneratedKey {
    generate_api_key_with_machine(api_key_secret, machine_id, &mut rand::thread_rng())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    const MACHINE: &str = "0123456789abcdef";

    #[test]
    fn crc_matches_node_vectors() {
        // Vectors produced by the JS implementation (node:crypto HMAC-SHA256):
        //   node -e "require('crypto').createHmac('sha256',S).update(M+K).digest('hex').slice(0,8)"
        assert_eq!(
            crc8(
                "endpoint-proxy-api-key-secret",
                "0123456789abcdef",
                "abc123"
            ),
            "3b4c47b0"
        );
        assert_eq!(
            crc8("spike-api-key-secret", "0123456789abcdef", "abc123"),
            "33c7d441"
        );
    }

    #[test]
    fn roundtrip_new_format() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        let g = generate_api_key_with_machine("s3cret", MACHINE, &mut rng);
        assert!(g.key.starts_with(&format!("sk-{MACHINE}-{}-", g.key_id)));
        assert_eq!(g.key_id.len(), 6);
        let p = parse_api_key("s3cret", &g.key).expect("valid");
        assert_eq!(p.machine_id.as_deref(), Some(MACHINE));
        assert_eq!(p.key_id, g.key_id);
        assert!(p.is_new_format);
    }

    #[test]
    fn rejects_tampered_crc_and_old_format_parses() {
        assert!(parse_api_key("s3cret", "sk-0123456789abcdef-abc123-deadbeef").is_none());
        let old = parse_api_key("s3cret", "sk-oldkey01").expect("old format");
        assert!(!old.is_new_format);
        assert_eq!(old.machine_id, None);
        assert!(parse_api_key("s3cret", "nope").is_none());
        assert!(parse_api_key("s3cret", "sk-a-b-c-d").is_none());
    }

    #[test]
    fn default_secret_constant() {
        assert_eq!(
            secret_with(DEFAULT_API_KEY_SECRET),
            "endpoint-proxy-api-key-secret"
        );
    }
}
