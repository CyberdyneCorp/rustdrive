//! The KMS port: the master key never leaves the KMS. It wraps tenant KEKs and tenant secrets
//! and signs audit checkpoints (Ed25519).
//!
//! Adapters: `vault-transit` and `local-file` in `crates/adapters/kms`.

use std::fmt;

use async_trait::async_trait;

use crate::error::AppError;

/// Name of a key held by the KMS (e.g. a Vault Transit key name).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KmsKeyId(pub String);

/// Key bytes as returned by the KMS. Kept only in memory, overwritten on drop, never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyMaterial(Vec<u8>);

impl KeyMaterial {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for KeyMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyMaterial([redacted; {} bytes])", self.0.len())
    }
}

impl Drop for KeyMaterial {
    fn drop(&mut self) {
        // Best effort without `unsafe`; the crypto crate's zeroizing types replace this.
        self.0.iter_mut().for_each(|b| *b = 0);
        std::hint::black_box(&self.0);
    }
}

#[async_trait]
pub trait Kms: Send + Sync + fmt::Debug {
    /// Encrypts `plaintext` (a KEK or tenant secret) under the master key `key`.
    async fn wrap(&self, key: &KmsKeyId, plaintext: &KeyMaterial) -> Result<Vec<u8>, AppError>;

    /// Reverses [`Self::wrap`]. Fails with `integrity` if the ciphertext was altered.
    async fn unwrap(&self, key: &KmsKeyId, wrapped: &[u8]) -> Result<KeyMaterial, AppError>;

    /// Generates `len` random bytes inside the KMS (new KEKs and tenant secrets).
    async fn random(&self, len: usize) -> Result<KeyMaterial, AppError>;

    /// Signs `message` with the Ed25519 key `key`; returns the 64-byte signature.
    async fn sign(&self, key: &KmsKeyId, message: &[u8]) -> Result<Vec<u8>, AppError>;

    /// The 32-byte Ed25519 public key of `key`, for verifying signatures offline.
    async fn public_key(&self, key: &KmsKeyId) -> Result<Vec<u8>, AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_material_is_never_printed() {
        let k = KeyMaterial::new(vec![0xAB; 32]);
        let text = format!("{k:?}");
        assert!(!text.contains("171") && !text.to_lowercase().contains("ab,"));
        assert!(text.contains("32 bytes"));
    }
}
