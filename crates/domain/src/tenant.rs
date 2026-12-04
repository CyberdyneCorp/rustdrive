//! Tenants and their key-encryption keys.

use std::fmt;

use crate::Timestamp;
use crate::ids::{BlobId, OrgId, SubjectId, TenantId};

/// The AEAD a tenant writes new blobs with. Each blob header names its cipher, so both decrypt
/// side by side after a switch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Cipher {
    #[default]
    XChaCha20Poly1305,
    Aes256Gcm,
}

impl Cipher {
    pub fn as_str(self) -> &'static str {
        match self {
            Cipher::XChaCha20Poly1305 => "xchacha20poly1305",
            Cipher::Aes256Gcm => "aes256gcm",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Cipher::XChaCha20Poly1305, Cipher::Aes256Gcm]
            .into_iter()
            .find(|c| c.as_str() == value)
    }
}

/// Version of a tenant KEK; DEKs record the version that wraps them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KekVersion(pub u32);

impl KekVersion {
    pub const FIRST: KekVersion = KekVersion(1);

    #[must_use]
    pub fn next(self) -> KekVersion {
        KekVersion(self.0 + 1)
    }
}

impl fmt::Display for KekVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}", self.0)
    }
}

/// A tenant: one Pyloros organization (resolved lazily on its first request).
///
/// The three tenant secrets are stored wrapped by the KMS master key and are distinct
/// (decision A8): the convergence secret derives convergent DEKs, the locator secret derives
/// dedup locators, and the object secret derives object names.
#[derive(Clone, PartialEq, Eq)]
pub struct Tenant {
    pub id: TenantId,
    pub org: OrgId,
    pub name: String,
    /// Random, non-identifying prefix for object keys.
    pub short_id: String,
    pub cipher: Cipher,
    /// KMS master key that wraps the tenant secrets and KEKs.
    pub kms_key_id: String,
    pub convergence_secret_wrapped: Vec<u8>,
    pub locator_secret_wrapped: Vec<u8>,
    pub object_secret_wrapped: Vec<u8>,
    pub quota_bytes: Option<u64>,
    pub created_at: Timestamp,
}

impl fmt::Debug for Tenant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tenant")
            .field("id", &self.id)
            .field("org", &self.org)
            .field("name", &self.name)
            .field("cipher", &self.cipher)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KekState {
    /// Wraps new DEKs. Exactly one per tenant.
    Active,
    /// Still unwraps DEKs not yet re-wrapped by a rotation.
    Retired,
    /// Shredded: every DEK it wrapped is unreadable.
    Destroyed,
}

impl KekState {
    pub fn as_str(self) -> &'static str {
        match self {
            KekState::Active => "active",
            KekState::Retired => "retired",
            KekState::Destroyed => "destroyed",
        }
    }
}

/// One version of a tenant's KEK, wrapped by the KMS master key.
#[derive(Clone, PartialEq, Eq)]
pub struct TenantKek {
    pub tenant: TenantId,
    pub version: KekVersion,
    /// `None` once destroyed.
    pub wrapped: Option<Vec<u8>>,
    pub kms_key_id: String,
    pub state: KekState,
    pub created_at: Timestamp,
}

impl fmt::Debug for TenantKek {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TenantKek")
            .field("tenant", &self.tenant)
            .field("version", &self.version)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationState {
    Running,
    Completed,
    Failed,
}

impl RotationState {
    pub fn as_str(self) -> &'static str {
        match self {
            RotationState::Running => "running",
            RotationState::Completed => "completed",
            RotationState::Failed => "failed",
        }
    }
}

/// Progress of a KEK rotation: re-wraps every DEK from `from` to `to`, batch by batch, and
/// resumes after `resume_after` when interrupted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRotation {
    pub id: uuid::Uuid,
    pub tenant: TenantId,
    pub from: KekVersion,
    pub to: KekVersion,
    pub state: RotationState,
    /// Last blob re-wrapped, in blob ID order.
    pub resume_after: Option<BlobId>,
    pub rewrapped: u64,
    pub started_by: SubjectId,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cipher_names_round_trip() {
        for c in [Cipher::XChaCha20Poly1305, Cipher::Aes256Gcm] {
            assert_eq!(Cipher::parse(c.as_str()), Some(c));
        }
        assert_eq!(Cipher::default(), Cipher::XChaCha20Poly1305);
        assert_eq!(Cipher::parse("rot13"), None);
    }

    #[test]
    fn kek_versions_increase() {
        assert_eq!(KekVersion::FIRST.next(), KekVersion(2));
    }
}
