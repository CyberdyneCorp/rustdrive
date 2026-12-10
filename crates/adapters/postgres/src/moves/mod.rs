//! The data plane of a tenant move (phase 8, decisions T16–T18): [`PgTenantMover`], the
//! [`TenantMover`] over the shards' pools.
//!
//! - [`manifest`]: every shard table with its move rule, in foreign-key order.
//! - `copy`: one table (or one copy group) from the source to the destination with binary
//!   `COPY`, explicit column lists and `rustdrive.tenant_import = on`.
//! - `checksum`: row count and order-independent digest of a tenant's rows of one table.
//! - `sequences`: the destination's sequences advanced past every copied value.
//! - [`logical`]: the replication plane of an online move (phase 9), [`PgTenantReplicator`].
//! - `verify_incremental`: the reads of an online move's three verification passes
//!   (phase 9), [`PgMoveVerifier`].
//! - `purge`: a departed tenant's rows deleted in batches, children first; never the blob
//!   store, which this adapter cannot even reach.
//!
//! Queries are checked at run time, not by `sqlx::query!`: most are built from the manifest's
//! table names and the columns the database reports. Identifiers come from the manifest or the
//! catalog and are always quoted; the tenant ID is a [`TenantId`] (a UUID), the only value
//! interpolated into a `COPY` statement, which takes no parameters.

mod checksum;
mod copy;
pub mod logical;
pub mod manifest;
mod purge;
mod sequences;
mod verify_incremental;

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_mover::{
    CopiedRows, PurgeProgress, TableChecksum, TenantMover,
};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use sqlx::{PgConnection, PgPool};

use crate::error::redact;

pub use logical::{PgTenantReplicator, ReplicationShard, ReplicatorSettings};
pub use verify_incremental::PgMoveVerifier;

/// One shard as the mover reaches it.
#[derive(Debug, Clone)]
pub struct MoverShard {
    /// The shard's API credential (`rustdrive_api`): reads and writes the tenant tables.
    pub api: PgPool,
    /// The shard's audit writer credential (`database.shards.<id>.audit_url`,
    /// `rustdrive_audit_writer`): the only role that may insert audit rows.
    pub audit: PgPool,
}

/// The [`TenantMover`] over every shard it is given.
pub struct PgTenantMover {
    shards: BTreeMap<ShardId, MoverShard>,
    retention: Duration,
}

impl fmt::Debug for PgTenantMover {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgTenantMover")
            .field("shards", &self.shards.keys().collect::<Vec<_>>())
            .field("retention", &self.retention)
            .finish_non_exhaustive()
    }
}

impl PgTenantMover {
    /// `retention` is `move.source_retention_hours`: how long a departed tenant's rows stay on
    /// its old shard before [`TenantMover::purge_departed`] may delete them.
    pub fn new(shards: BTreeMap<ShardId, MoverShard>, retention: Duration) -> Self {
        Self { shards, retention }
    }

    fn shard(&self, id: &ShardId) -> Result<&MoverShard, AppError> {
        self.shards
            .get(id)
            .ok_or_else(|| AppError::invalid(format!("shard {id} is not served by this mover")))
    }

    /// What is wrong between the manifest and `shard`'s schema (see [`manifest::check`]).
    pub async fn check_manifest(&self, shard: &ShardId) -> Result<Vec<String>, AppError> {
        manifest::check(&self.shard(shard)?.api).await
    }
}

#[async_trait]
impl TenantMover for PgTenantMover {
    fn tables(&self) -> Vec<String> {
        manifest::copied_tables()
    }

    async fn copy_table(
        &self,
        from: &ShardId,
        to: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<CopiedRows, AppError> {
        let entry = copied_entry(table)?;
        let sides = copy::Sides {
            from: self.shard(from)?,
            to: self.shard(to)?,
            retention: self.retention,
        };
        copy::copy_table(&sides, tenant, entry).await
    }

    async fn checksum(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<TableChecksum, AppError> {
        let entry = copied_entry(table)?;
        checksum::checksum(&self.shard(shard)?.api, tenant, entry).await
    }

    async fn advance_sequences(&self, from: &ShardId, to: &ShardId) -> Result<(), AppError> {
        sequences::advance(&self.shard(from)?.api, &self.shard(to)?.api).await
    }

    async fn may_receive(&self, shard: &ShardId, tenant: TenantId) -> Result<bool, AppError> {
        purge::may_receive(&self.shard(shard)?.api, tenant, self.retention).await
    }

    async fn departed(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError> {
        purge::departed(&self.shard(shard)?.api, self.retention).await
    }

    async fn purge_departed(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        batch_rows: u32,
    ) -> Result<PurgeProgress, AppError> {
        if batch_rows == 0 {
            return Err(AppError::invalid("a purge batch holds at least one row"));
        }
        purge::purge(&self.shard(shard)?.api, tenant, self.retention, batch_rows).await
    }
}

/// The manifest entry of a copied `table`; 400 `invalid` for any other.
fn copied_entry(table: &str) -> Result<&'static manifest::Entry, AppError> {
    manifest::entry_of(table)
        .filter(|e| e.copied())
        .ok_or_else(|| AppError::invalid(format!("{table} is not copied by a tenant move")))
}

/// A failed query on a shard: connection trouble is 503 `shard_unavailable` (the move aborts
/// and may be retried), anything else `internal`.
#[allow(
    clippy::needless_pass_by_value,
    reason = "shaped for `map_err(shard_err)`"
)]
pub(crate) fn shard_err(err: sqlx::Error) -> AppError {
    let message = redact(&err);
    match err {
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_) => {
            AppError::shard_unavailable().with_source(message)
        }
        _ => AppError::internal(message),
    }
}

/// A column of a table: its name and its type as the database prints it.
type Column = (String, String);

/// The stored columns of `table` (generated and dropped ones excluded), in table order.
async fn columns(conn: &mut PgConnection, table: &str) -> Result<Vec<Column>, AppError> {
    sqlx::query_as(
        "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod)
         FROM pg_attribute a
         WHERE a.attrelid = to_regclass('public.' || quote_ident($1))
           AND a.attnum > 0 AND NOT a.attisdropped AND a.attgenerated = ''
         ORDER BY a.attnum",
    )
    .bind(table)
    .fetch_all(conn)
    .await
    .map_err(shard_err)
}

/// A quoted identifier (`"name"`, inner quotes doubled).
fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A comma-separated list of quoted column names.
fn column_list<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    names.into_iter().map(ident).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_quoted() {
        assert_eq!(ident("offset"), "\"offset\"");
        assert_eq!(ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(column_list(["a", "b"]), "\"a\", \"b\"");
    }

    #[test]
    fn only_copied_tables_are_accepted() {
        assert!(copied_entry("nodes").is_ok());
        for table in ["audit_pending", "tenant_residency", "secrets"] {
            let err = copied_entry(table).unwrap_err();
            assert_eq!(err.code(), rustdrive_application::ErrorCode::InvalidRequest);
        }
    }

    #[test]
    fn connection_failures_are_shard_unavailable() {
        let err = shard_err(sqlx::Error::PoolTimedOut);
        assert_eq!(err.code(), AppError::shard_unavailable().code());
        assert_eq!(
            shard_err(sqlx::Error::RowNotFound).code(),
            rustdrive_application::ErrorCode::Internal
        );
    }
}
