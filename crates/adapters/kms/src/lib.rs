//! KMS adapters behind the application [`Kms`](rustdrive_application::ports::Kms) port.
//!
//! - [`VaultTransitKms`]: the transit engine of `HashiCorp` Vault or `OpenBao`. Wrapping is
//!   transit `encrypt`/`decrypt` of the key bytes; signing uses a transit `ed25519` key.
//! - [`LocalFileKms`]: one 256-bit master secret in a local file, for development and tests.
//!   Per-key wrapping keys and Ed25519 signing keys are derived from it with HKDF-SHA256.
//!
//! Both adapters pass the same test suite (`tests/suite.rs`). No adapter puts key material or
//! tokens in `Debug` output, logs or errors.

mod error;
mod local_file;
mod vault;

pub use error::SetupError;
pub use local_file::LocalFileKms;
pub use vault::{SIGNING_KEY_VERSION, VaultSettings, VaultTransitKms};

use ed25519_dalek::{Signature, VerifyingKey};

/// Checks an Ed25519 `signature` of `message` against a 32-byte `public_key`, as returned by
/// `Kms::public_key`. Strict verification: malleable signatures and weak keys are rejected.
pub fn verify_ed25519(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let Ok(key_bytes) = <&[u8; 32]>::try_from(public_key) else {
        return false;
    };
    let Ok(key) = VerifyingKey::from_bytes(key_bytes) else {
        return false;
    };
    let Ok(signature) = Signature::from_slice(signature) else {
        return false;
    };
    key.verify_strict(message, &signature).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_rejects_malformed_inputs() {
        assert!(!verify_ed25519(&[0; 31], b"m", &[0; 64]));
        assert!(!verify_ed25519(&[0; 32], b"m", &[0; 63]));
        assert!(!verify_ed25519(&[0; 32], b"m", &[0; 64]));
    }
}
