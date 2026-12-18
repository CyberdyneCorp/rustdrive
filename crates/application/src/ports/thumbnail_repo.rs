//! Thumbnail records (change `thumbnails-previews`, TH7 and TH8): one per source blob and
//! size, in `thumbnails`. Reached through [`crate::uow::Tx::thumbnails`], so a record is
//! written, and dropped, in the transaction that checks its source.
//!
//! A ready record names the picture's blob, an ordinary row of [`crate::ports::BlobRepo`] with
//! one reference. Dropping a record does not touch that blob: `drop_thumbnails` destroys its key
//! and releases its reference with what [`ThumbnailRepo::drop_by_source`] returns. A source
//! blob, or a picture, whose record is still there cannot be deleted (the foreign keys do not
//! cascade).

use async_trait::async_trait;
use rustdrive_domain::{BlobId, KekVersion, TenantId, Thumbnail, ThumbnailSize};

use crate::error::AppError;

#[async_trait]
pub trait ThumbnailRepo: Send {
    /// The record of `source`'s thumbnail of `size`, if any.
    async fn find(
        &mut self,
        tenant: TenantId,
        source: BlobId,
        size: ThumbnailSize,
    ) -> Result<Option<Thumbnail>, AppError>;

    /// Locks `source`'s blob row, the tenant's KEK that wraps its key and the tenant's KEK
    /// `kek` (which wraps the picture's) until the transaction ends, against a shred, a
    /// collection or a release of its last reference (TH8), and tells whether a thumbnail of it
    /// may be stored: the source is active and referenced, and neither KEK is destroyed. After
    /// a tenant shred the picture's KEK may be the fresh one: the source's tells. `false` when
    /// a row is missing.
    async fn lock_source(
        &mut self,
        tenant: TenantId,
        source: BlobId,
        kek: KekVersion,
    ) -> Result<bool, AppError>;

    /// Records the outcome of a decode, replacing a refused or failed record of the same source
    /// and size (a retry, or a newer decoder). `false`, and nothing changes, when a ready one is
    /// there: its picture stays. Both blobs must be the tenant's.
    async fn record(&mut self, thumbnail: &Thumbnail) -> Result<bool, AppError>;

    /// Deletes the records of `sources`, every size, and returns them; the ready ones name the
    /// pictures whose key and reference the caller drops in the same transaction.
    async fn drop_by_source(
        &mut self,
        tenant: TenantId,
        sources: &[BlobId],
    ) -> Result<Vec<Thumbnail>, AppError>;

    /// The tenant's sources that have a record, in ID order after `after`, at most `limit`: the
    /// purge's next batch.
    async fn sources(
        &mut self,
        tenant: TenantId,
        after: Option<BlobId>,
        limit: u16,
    ) -> Result<Vec<BlobId>, AppError>;
}
