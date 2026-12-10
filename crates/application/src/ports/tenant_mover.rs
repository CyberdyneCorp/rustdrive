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
//!   table (a resumed copy does not duplicate rows; the copy of the first table clears every
//!   table); the source must be `fenced` and the destination `importing`, so nothing else
//!   writes the source or reads the destination. A table copied with its group's first table
//!   (a deferred foreign key cycle) is not copied again: the call reports its rows there.
//! - [`TenantMover::purge_departed`] deletes at most `batch_rows` rows per call and reports
//!   whether anything is left; it refuses unless the tenant [may be purged](purgeable) there.
//!
//! Blob objects are never copied or deleted: keys do not name the shard (T19).

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;

use crate::error::AppError;

/// The shortest time a tenant's rows stay on a shard it left, whatever the configured source
/// retention: the shard itself enforces it (migration 1121) for the audit chain.
pub const MIN_SOURCE_RETENTION: Duration = Duration::from_hours(1);

/// Whether a tenant's rows may be purged from a shard (T18): the shard holds it `importing` or
/// `departed`, and either never served it (`served` false: the partial copy an aborted move
/// leaves on its destination, whose source still holds everything) or it left longer than
/// `retention` ago, and never less than [`MIN_SOURCE_RETENTION`] ago. `left_ago` is how long
/// ago it last left (`fenced` -> `departed`), `None` if it never did.
pub fn purgeable(
    importing_or_departed: bool,
    served: bool,
    left_ago: Option<Duration>,
    retention: Duration,
) -> bool {
    let wait = retention.max(MIN_SOURCE_RETENTION);
    importing_or_departed && (!served || left_ago.is_some_and(|ago| ago >= wait))
}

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
    /// already holds of them. 409 `conflict` unless `from` holds the tenant `fenced` and `to`
    /// `importing`; 400 `invalid` for a table outside [`Self::tables`]; 503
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

    /// Whether a move may bring `tenant` to `shard`: the shard holds no residency of it, or
    /// one it may purge ([`purgeable`]). A shard the tenant left less than the source
    /// retention ago keeps its rows until then, so a copy there would be refused (409) after
    /// the fence; the move's `planned` checks ask first.
    async fn may_receive(&self, shard: &ShardId, tenant: TenantId) -> Result<bool, AppError>;

    /// The `departed` tenants of `shard` that may be purged there ([`purgeable`], with the
    /// source retention `move.source_retention_hours`) and still have rows there, oldest
    /// first: the work list of `tenants.departed_purge`.
    async fn departed(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError>;

    /// Deletes at most `batch_rows` of `tenant`'s rows on `shard`, children first (T18).
    /// Refuses (409 `conflict`) unless the tenant may be purged there ([`purgeable`]). Never
    /// calls blob storage.
    async fn purge_departed(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        batch_rows: u32,
    ) -> Result<PurgeProgress, AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_hours(24);

    #[test]
    fn a_served_tenant_waits_for_the_retention_and_the_floor() {
        assert!(!purgeable(false, false, None, DAY), "active or fenced");
        assert!(purgeable(true, false, None, DAY), "never served");
        assert!(!purgeable(true, true, None, DAY), "served, never left");
        assert!(!purgeable(true, true, Some(DAY / 2), DAY));
        assert!(purgeable(true, true, Some(DAY), DAY));
        let half = MIN_SOURCE_RETENTION / 2;
        assert!(!purgeable(true, true, Some(half), Duration::ZERO), "floor");
        assert!(purgeable(
            true,
            true,
            Some(MIN_SOURCE_RETENTION),
            Duration::ZERO
        ));
    }
}
