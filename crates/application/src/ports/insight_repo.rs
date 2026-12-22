//! Insight records (change `ai-metadata-pipeline`, AI8, AI10 and AI15): one per source blob, in
//! `ai_insights`. Reached through [`crate::uow::Tx::insights`], so a record is written, and
//! dropped, in the transaction that checks its source.
//!
//! A ready record names the document's blob, an ordinary row of [`crate::ports::BlobRepo`] with
//! one reference. Dropping a record does not touch that blob: whoever drops it destroys its key
//! and releases its reference, with what [`InsightRepo::drop_by_source`] returns. A source
//! blob, or a document, whose record is still there cannot be deleted (the foreign keys do not
//! cascade).
//!
//! [`InsightRepo::waiting_due`] and [`InsightRepo::without_eligible_file`] are the work lists of
//! the `ai.sweep` singleton: with [`InsightRepo::count_waiting`] they read every tenant that is `active` on the shard.

use async_trait::async_trait;
use rustdrive_domain::{AiProvider, BlobId, Insight, KekVersion, TenantId, Timestamp};

use crate::error::AppError;

#[async_trait]
pub trait InsightRepo: Send {
    /// The record of `source`'s insights, if any.
    async fn find(&mut self, tenant: TenantId, source: BlobId)
    -> Result<Option<Insight>, AppError>;

    /// Locks `source`'s blob row, the tenant's KEK that wraps its key and the tenant's KEK
    /// `kek` (which wraps the document's) until the transaction ends, as
    /// [`crate::ports::ThumbnailRepo::lock_source`] does, and tells whether insights of it may
    /// be stored: the source is active and referenced, and neither KEK is destroyed. The
    /// consent is a lock of its own, taken before: [`crate::ports::AiConsentRepo::lock`].
    async fn lock_source(
        &mut self,
        tenant: TenantId,
        source: BlobId,
        kek: KekVersion,
    ) -> Result<bool, AppError>;

    /// Locks `source`'s blob row against [`Self::lock_source`] until the transaction ends, for a
    /// deletion somebody asks for: whoever queues a job or stores insights of `source` holds that
    /// lock, so what the deletion finds afterwards stays as it is. Without the blob nothing
    /// happens.
    async fn lock_source_for_deletion(
        &mut self,
        tenant: TenantId,
        source: BlobId,
    ) -> Result<(), AppError>;

    /// Records the outcome of an attempt, replacing a refused, failed or waiting record of the
    /// same source. `false`, and nothing changes, when a ready one is there: its document
    /// stays, and making it again starts with dropping it. Both blobs must be the tenant's.
    async fn record(&mut self, insight: &Insight) -> Result<bool, AppError>;

    /// Deletes the records of `sources` and returns them; the ready ones name the documents
    /// whose key and reference the caller drops in the same transaction.
    async fn drop_by_source(
        &mut self,
        tenant: TenantId,
        sources: &[BlobId],
    ) -> Result<Vec<Insight>, AppError>;

    /// The tenant's sources that have a record, in ID order after `after`, at most `limit`: the
    /// purge's next batch.
    async fn sources(
        &mut self,
        tenant: TenantId,
        after: Option<BlobId>,
        limit: u16,
    ) -> Result<Vec<BlobId>, AppError>;

    /// The waiting records whose time has come at `now`, of tenants whose consent is in force for
    /// `provider`, the longest due first, at most `limit`.
    async fn waiting_due(
        &mut self,
        provider: &AiProvider,
        now: Timestamp,
        limit: u16,
    ) -> Result<Vec<Insight>, AppError>;

    /// How many records of the shard are waiting, due or not (the `rustdrive_ai_waiting` gauge).
    async fn count_waiting(&mut self) -> Result<u64, AppError>;

    /// The sources with a record that no eligible file holds any more, in tenant and source
    /// order after `after`, at most `limit` (deletion path P36). An eligible file is one below
    /// no confidential folder and not quarantined, with the content in any of its versions: a
    /// trashed file, or one whose newer version replaced the content, may be restored.
    async fn without_eligible_file(
        &mut self,
        after: Option<(TenantId, BlobId)>,
        limit: u16,
    ) -> Result<Vec<(TenantId, BlobId)>, AppError>;
}
