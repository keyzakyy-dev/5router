//! Password verification compatible with `bcryptjs` hashes stored by the Node build.
//! Only verification is ported: the Rust build never mints new hashes differently
//! (it calls `bcrypt::hash` with the same cost of 10 when it does).

pub use bcrypt;

/// Port of `verifyDashboardPassword`'s hash branch: `bcrypt.compare(password, storedHash)`.
/// `bcryptjs` fails closed (returns false) on malformed hashes; so does this.
pub fn verify_hash(password: &str, stored_hash: &str) -> bool {
    bcrypt::verify(password, stored_hash).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Produced by bcryptjs (cost 10) — must keep verifying in Rust forever.
    const NODE_HASH: &str = "$2b$10$hu0DzQ/D1InQdqPg4tFhW.k6cTKP6ACeW0DZxqL92b1CfpZvnbXn2";

    #[test]
    fn legacy_node_hash_verifies() {
        assert!(verify_hash("123456", NODE_HASH));
        assert!(!verify_hash("wrong", NODE_HASH));
        assert!(!verify_hash("123456", "not-a-hash"));
    }

    #[test]
    fn rust_minted_hash_verifies_in_rust() {
        let h = bcrypt::hash("s3cret", 10).unwrap();
        assert!(verify_hash("s3cret", &h));
    }
}
