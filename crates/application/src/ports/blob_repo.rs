//! Blob records: locators, wrapped DEKs and reference counts. Reached through
//! [`crate::uow::Tx::blobs`]. The bytes themselves go through
//! [`crate::ports::blob_store::BlobStore`].

use async_trait::async_trait;
use rustdrive_domain::{Blob, BlobId, KekVersion, Locator, TenantId};

use crate::error::AppError;

#[async_trait]
pub trait BlobRepo: Send {
    async fn get(&mut self, tenant: TenantId, id: BlobId) -> Result<Option<Blob>, AppError>;

    /// The tenant's readable blob with this locator, locked until the transaction ends. A
    /// destroyed blob, or one whose KEK was destroyed, is never returned.
    async fn find_by_locator(
        &mut self,
        tenant: TenantId,
        locator: &Locator,
    ) -> Result<Option<Blob>, AppError>;

    /// Inserts `blob`, or returns the existing blob with the same locator (a concurrent upload
    /// of the same content won; the caller drops its staged copy). Confidential blobs have no
    /// locator and are always inserted. Unreadable blobs never dedup: a blob under a destroyed
    /// KEK is marked destroyed (losing its locator) before the insert.
    async fn insert_or_get(&mut self, blob: &Blob) -> Result<Blob, AppError>;

    /// Adds `delta` to the reference count and returns the new count. Fails rather than go
    /// below zero. Phase 1 never deletes a blob, even at zero.
    async fn add_refs(&mut self, tenant: TenantId, id: BlobId, delta: i64)
    -> Result<u64, AppError>;

    /// Crypto-shreds: erases the wrapped DEK and the locator and marks the blob destroyed, so
    /// the same content uploaded again becomes a new blob. Only active blobs need unique
    /// object keys: the new blob may reuse the destroyed one's convergent object key.
    async fn destroy(&mut self, tenant: TenantId, id: BlobId) -> Result<(), AppError>;

    /// Live blobs whose DEK is not wrapped by `target` yet, in ID order after `after`: the
    /// rotation job's next batch.
    async fn needing_rewrap(
        &mut self,
        tenant: TenantId,
        target: KekVersion,
        after: Option<BlobId>,
        limit: u16,
    ) -> Result<Vec<Blob>, AppError>;

    async fn rewrap(
        &mut self,
        tenant: TenantId,
        id: BlobId,
        wrapped_dek: &[u8],
        version: KekVersion,
    ) -> Result<(), AppError>;
}
