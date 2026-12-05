//! Link passwords, stored as Argon2id PHC strings (decision B8).
//!
//! Hashing and verifying are deliberately slow (Argon2id with the crate's defaults: 19 MiB,
//! two passes), so callers run them off the async executor.

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};

use crate::error::CryptoError;

/// The PHC string (`$argon2id$v=19$...`) of `password` with a fresh random salt.
pub fn hash_password(password: &str) -> Result<String, CryptoError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|_| CryptoError::Random)
}

/// Whether `password` matches `phc`. A malformed `phc` matches nothing.
pub fn verify_password(password: &str, phc: &str) -> bool {
    PasswordHash::new(phc).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hash_verifies_its_password_only() {
        let phc = hash_password("correct horse").unwrap();
        assert!(phc.starts_with("$argon2id$v=19$"), "{phc}");
        assert!(verify_password("correct horse", &phc));
        assert!(!verify_password("Correct horse", &phc));
        assert_ne!(phc, hash_password("correct horse").unwrap(), "salted");
    }

    #[test]
    fn a_malformed_hash_matches_nothing() {
        assert!(!verify_password("", "not a phc string"));
        assert!(!verify_password("x", ""));
    }
}
