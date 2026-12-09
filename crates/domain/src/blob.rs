//! Blobs: encrypted content in the blob store, shared by versions through a reference count.

use std::fmt;

use crate::Timestamp;
use crate::ids::{BlobId, TenantId};
use crate::tenant::{Cipher, KekVersion};

/// Per-tenant dedup identity of content: `HMAC(tenant locator secret, SHA-256(plaintext))`.
/// Distinct from the object key, which uses the tenant's object secret (decision A8).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Locator(pub Vec<u8>);

impl fmt::Debug for Locator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Locator(..)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobState {
    Active,
    /// The DEK (or the tenant KEK) was shredded; the content is unreadable everywhere.
    Destroyed,
    /// Unreferenced past the grace period and claimed by blob GC, which deletes its object and
    /// then the row. It has no locator, so dedup never finds it, and it can gain no reference.
    Collecting,
}

impl BlobState {
    pub fn as_str(self) -> &'static str {
        match self {
            BlobState::Active => "active",
            BlobState::Destroyed => "destroyed",
            BlobState::Collecting => "collecting",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Blob {
    pub id: BlobId,
    pub tenant: TenantId,
    /// `None` for confidential content, which never dedups.
    pub locator: Option<Locator>,
    /// Name in the blob store.
    pub object_key: String,
    /// Plaintext size in bytes.
    pub size: u64,
    /// Versions referencing this blob. At zero, blob GC collects it after a grace period.
    pub refcount: u64,
    /// DEK wrapped by the tenant KEK `kek_version`; `None` once destroyed.
    pub wrapped_dek: Option<Vec<u8>>,
    pub kek_version: KekVersion,
    pub cipher: Cipher,
    pub segment_size: u32,
    pub confidential: bool,
    pub state: BlobState,
    pub created_at: Timestamp,
}

impl fmt::Debug for Blob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Blob")
            .field("id", &self.id)
            .field("tenant", &self.tenant)
            .field("size", &self.size)
            .field("refcount", &self.refcount)
            .field("kek_version", &self.kek_version)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}
