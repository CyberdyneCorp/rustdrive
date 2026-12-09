//! Holds (streams.md S11): references that do not count in `blobs.refcount` but still need the
//! blob's object, such as phase-6 site snapshots, pins being made and archives pending. GC asks
//! in its claim transaction and skips every held blob.

use std::collections::HashSet;
use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{BlobId, TenantId};

use crate::error::AppError;
use crate::uow::Tx;

#[async_trait]
pub trait BlobHolds: Send + Sync + fmt::Debug {
    /// The subset of the tenant's `blob_ids` that something still holds.
    async fn held(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        blob_ids: &[BlobId],
    ) -> Result<HashSet<BlobId>, AppError>;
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
    ) -> Result<HashSet<BlobId>, AppError> {
        Ok(HashSet::new())
    }
}
