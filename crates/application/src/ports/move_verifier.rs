//! The verification plane of an online tenant move (phase 9, decision L15): the reads its three
//! passes make on the shards. A service port, outside any shard transaction: each call opens
//! its own connection to the shard it names.
//!
//! - Pass 1 (before the fence) compares the tenant's rows of each table in key-range chunks
//!   ([`MoveVerifier::chunk`]), reading the source's WAL position before each source chunk
//!   ([`MoveVerifier::current_lsn`]).
//! - Pass 2 (under the fence) compares the rows the destination applied since pass 1
//!   ([`MoveVerifier::row_digests`]) and checks that every replicated event is `moved_in`
//!   ([`MoveVerifier::not_moved_in`]).
//! - Pass 3 (after cut-over) checksums every table on the destination as of cut-over: a
//!   snapshot exported just before the destination became `active`
//!   ([`MoveVerifier::export_snapshot`]) and held by this process for at most `hold_for`
//!   (`move.online.post_verify_timeout_seconds`), read by [`MoveVerifier::snapshot_checksum`].
//!   A process that stops loses its snapshots: pass 3 then records `incomplete`.
//!
//! Digests use the phase-8 checksum's row text (the manifest's columns sorted by name, the
//! columns the destination sets on import left out), so a chunk spanning a whole table has
//! the digest of [`TenantMover::checksum`](super::tenant_mover::TenantMover::checksum). A
//! table outside the copy manifest is 400 `invalid`; a shard that cannot be reached is 503
//! `shard_unavailable`.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use serde_json::Value;

use crate::error::AppError;
use crate::ports::tenant_mover::TableChecksum;
use crate::ports::tenant_moves::MoveId;
use crate::ports::tenant_replicator::Lsn;

/// A range of primary keys, as JSON objects of the key's columns: rows after `after` (from
/// the first when `None`) up to and including `through` (to the last when `None`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeyRange {
    pub after: Option<Value>,
    pub through: Option<Value>,
}

/// A tenant's rows of one table in a [`KeyRange`], summarized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub rows: u64,
    /// Order-independent, as the phase-8 checksum's.
    pub digest: String,
    /// The key of the chunk's last row; `None` for an empty chunk.
    pub last: Option<Value>,
}

/// The text a key is compared by: the canonical JSON of its object.
pub fn key_text(key: &Value) -> String {
    serde_json_canonicalizer::to_string(key).unwrap_or_else(|_| key.to_string())
}

#[async_trait]
pub trait MoveVerifier: Send + Sync + fmt::Debug {
    /// The shard's current WAL position (`pg_current_wal_lsn()`).
    async fn current_lsn(&self, shard: &ShardId) -> Result<Lsn, AppError>;

    /// `tenant`'s rows of `table` on `shard` within `range`, in key order, at most `limit` of
    /// them (all when `None`).
    async fn chunk(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
        range: &KeyRange,
        limit: Option<u32>,
    ) -> Result<Chunk, AppError>;

    /// The digest of each row of `table` whose key is in `keys`, by [`key_text`]; a key with
    /// no row (a deleted row) is absent.
    async fn row_digests(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
        keys: &[Value],
    ) -> Result<BTreeMap<String, String>, AppError>;

    /// How many of `tenant`'s events on `shard` with `seq` after `after` (from the first when
    /// `None`) and up to `through` (to the last when `None`) are not `moved_in`.
    async fn not_moved_in(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        after: Option<i64>,
        through: Option<i64>,
    ) -> Result<u64, AppError>;

    /// Opens a `REPEATABLE READ` transaction on `shard`, exports its snapshot for move `id`
    /// and holds it for at most `hold_for`; returns the snapshot's name. A snapshot already
    /// held for `id` is replaced.
    async fn export_snapshot(
        &self,
        shard: &ShardId,
        id: MoveId,
        hold_for: Duration,
    ) -> Result<String, AppError>;

    /// The phase-8 checksum of `tenant`'s rows of `table` as of move `id`'s snapshot on
    /// `shard`; `None` when this process no longer holds that snapshot (released, expired, or
    /// exported by another process).
    async fn snapshot_checksum(
        &self,
        shard: &ShardId,
        id: MoveId,
        tenant: TenantId,
        table: &str,
    ) -> Result<Option<TableChecksum>, AppError>;

    /// Ends the transaction holding move `id`'s snapshot, if any.
    async fn release_snapshot(&self, id: MoveId);
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn keys_compare_by_canonical_text() {
        let a = json!({"tenant_id": "t", "seq": 7});
        let b = json!({"seq": 7, "tenant_id": "t"});
        assert_eq!(key_text(&a), key_text(&b));
        assert_eq!(key_text(&a), r#"{"seq":7,"tenant_id":"t"}"#);
        assert_ne!(key_text(&a), key_text(&json!({"seq": 8, "tenant_id": "t"})));
    }
}
