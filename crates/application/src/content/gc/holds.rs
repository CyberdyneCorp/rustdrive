//! Holds (streams.md S11): references that do not count in `blobs.refcount` but still need the
//! blob's object, such as phase-6 site snapshots, pins being made and archives pending. GC asks
//! in its claim transaction and skips every held blob.

use std::collections::HashMap;
use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{BlobId, TenantId};

use crate::error::AppError;
use crate::uow::Tx;

/// What holds a blob: the `source` label of `rustdrive_gc_held_total`. A blob several sources
/// hold counts once, for the first of them in this order (the declaration order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HoldSource {
    /// A snapshot of a site in `building`: its build job reads the ciphertext.
    SiteBuild,
    /// An IPFS pin in `pinning`: its job adds the ciphertext to the node.
    IpfsPin,
    /// An Arweave archive in `pending`: its job uploads the ciphertext.
    ArweaveArchive,
    /// Any other site snapshot: the `sites` role serves its files from the blob store.
    SiteSnapshot,
}

impl HoldSource {
    pub const ALL: [Self; 4] = [
        Self::SiteBuild,
        Self::IpfsPin,
        Self::ArweaveArchive,
        Self::SiteSnapshot,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SiteBuild => "site_build",
            Self::IpfsPin => "ipfs_pin",
            Self::ArweaveArchive => "arweave_archive",
            Self::SiteSnapshot => "site_snapshot",
        }
    }

    /// The source named `name` ([`HoldSource::as_str`]).
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == name)
    }
}

#[async_trait]
pub trait BlobHolds: Send + Sync + fmt::Debug {
    /// The tenant's `blob_ids` that something still holds, each with the first source (in
    /// [`HoldSource`] order) that holds it.
    async fn held(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        blob_ids: &[BlobId],
    ) -> Result<HashMap<BlobId, HoldSource>, AppError>;
}

/// Phases 1 to 5: every reference is in the reference count, so nothing else holds a blob.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHolds;

#[async_trait]
impl BlobHolds for NoHolds {
    async fn held(
        &self,
        _tx: &mut dyn Tx,
        _tenant: TenantId,
        _blob_ids: &[BlobId],
    ) -> Result<HashMap<BlobId, HoldSource>, AppError> {
        Ok(HashMap::new())
    }
}
