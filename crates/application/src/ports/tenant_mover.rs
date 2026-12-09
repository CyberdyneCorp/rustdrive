//! The data plane of a tenant move (phase 8, decisions T16–T18): copying one tenant's rows of
//! one table between two shards, checksumming them, advancing the destination's sequences, and
//! purging a departed tenant's rows. A service port, outside any shard transaction: each call
//! opens its own connections to the shards it names.
//!
//! The production adapter (`PgTenantMover`, `postgres/src/moves/`) follows the table manifest
//! (T17); the move state machine (`tenancy/moves/`) decides when each call runs and never
//! touches a shard's rows itself. Every call is idempotent for its arguments, so a mover that
//! resumes a step repeats it safely:
//!
//! - [`TenantMover::copy_table`] replaces whatever the destination holds of the tenant in that
//!   table (a resumed copy does not duplicate rows); the destination residency is `importing`,
//!   so nothing else reads them.
//! - [`TenantMover::purge_departed`] deletes at most `batch_rows` rows per call and reports
//!   whether anything is left; it refuses unless the tenant is `departed` on that shard past
//!   the retention, or `importing` there (an aborted move's partial copy).
//!
//! Blob objects are never copied or deleted: keys do not name the shard (T19).

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;

use crate::error::AppError;

/// One table's copy: rows written on the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopiedRows(pub u64);

/// A tenant's rows of one table on one shard, summarized for verification (T16 `verifying`):
/// equal on both shards when the copy is complete and untampered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableChecksum {
    pub table: String,
    pub rows: u64,
    /// An order-independent digest over the rows' text, lower-case hex.
    pub digest: String,
}

/// What one purge call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PurgeProgress {
    /// Rows deleted by this call.
    pub deleted: u64,
    /// Nothing of the tenant is left on the shard.
    pub done: bool,
}

#[async_trait]
pub trait TenantMover: Send + Sync + fmt::Debug {
    /// The tables a move copies, in foreign-key order (parents first): the manifest's `copy`,
    /// `copy_events`, `copy_audit` and `copy_identity` rules. Purges run in reverse.
    fn tables(&self) -> Vec<String>;

    /// Copies `tenant`'s rows of `table` from shard `from` to shard `to`, replacing what `to`
    /// already holds of them. 400 `invalid` for a table outside [`Self::tables`]; 503
    /// `shard_unavailable` when either shard cannot be reached.
    async fn copy_table(
        &self,
        from: &ShardId,
        to: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<CopiedRows, AppError>;

    /// The row count and digest of `tenant`'s rows of `table` on `shard`.
    async fn checksum(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<TableChecksum, AppError>;

    /// Advances `to`'s event sequence and identity columns past every value copied from `from`
    /// (`greatest(dest, source)`, T9), so the tenant's next number on `to` exceeds each copied
    /// one. Never moves a sequence backwards.
    async fn advance_sequences(&self, from: &ShardId, to: &ShardId) -> Result<(), AppError>;

    /// The tenants departed from `shard` longer ago than the source retention
    /// (`move.source_retention_hours`) that still have rows there, oldest departure first: the
    /// work list of `tenants.departed_purge`.
    async fn departed(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError>;

    /// Deletes at most `batch_rows` of `tenant`'s rows on `shard`, children first (T18).
    /// Refuses (409 `conflict`) unless the tenant is `departed` there for longer than the
    /// source retention, or `importing` (the partial copy an aborted move leaves on its
    /// destination, which never served the tenant). Never calls blob storage.
    async fn purge_departed(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        batch_rows: u32,
    ) -> Result<PurgeProgress, AppError>;
}
