//! Tenant moves (phase 8, decision T16): the catalog, a pool per configured shard, and the
//! move use cases over them, for `rustdrive admin tenant move|move-status|move-abort` and the
//! `tenants.mover` catalog singleton.
//!
//! The rows move through the [`TenantMover`] adapter of W2-MOVE-COPY (`PgTenantMover`); until
//! it lands, [`NoCopy`] stands in: its manifest is empty, so every move is refused with 503
//! `unavailable` before anything is recorded or fenced. The singleton is built here ([`mover_task`]); the
//! per-shard worker runtime (W2-RUNTIME) registers it on the catalog's lock pool.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow};
use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::tenant_mover::{
    CopiedRows, PurgeProgress, TableChecksum, TenantMover,
};
use rustdrive_application::tenancy::moves::{MoveDeps, MoveSettings, MoverTask, TenantMoves};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgShardMoveControl, PgTenantDirectory};
use rustdrive_postgres::{Database, DbSettings};
use secrecy::ExposeSecret;

use crate::config::Config;
use crate::config::MoveConfig;

/// Connections per shard a move uses: its own statements and the copy's (one at a time).
const SHARD_CONNECTIONS: u32 = 4;
/// How often the `tenants.mover` singleton looks for claimable moves.
#[allow(
    dead_code,
    reason = "registered by the per-shard worker runtime (W2-RUNTIME)"
)]
pub const MOVER_INTERVAL: Duration = Duration::from_secs(5);

/// The move settings of `move.*`.
pub fn settings(config: &MoveConfig) -> MoveSettings {
    MoveSettings {
        max_fenced: Duration::from_secs(config.max_fenced_seconds),
        drain_timeout: Duration::from_secs(config.drain_timeout_seconds),
        source_retention: Duration::from_hours(config.source_retention_hours),
        batch_rows: config.copy_batch_rows,
        ..MoveSettings::default()
    }
}

/// The catalog's pool: `database.catalog.url`, else shard `s0`'s database (single-database
/// installations and the shard form without a catalog of its own).
pub fn catalog(config: &Config) -> anyhow::Result<CatalogDb> {
    let catalog = config.database.catalog_connection();
    let url = if let Some(url) = catalog.url {
        url.expose_secret().to_owned()
    } else {
        let shards = config.database.shard_connections()?;
        let s0 = shards
            .get(&ShardId::single())
            .ok_or_else(|| anyhow!("database.catalog.url is not set and there is no shard s0"))?;
        s0.url.expose_secret().to_owned()
    };
    Ok(CatalogDb::connect_lazy(&DbSettings {
        url,
        max_connections: catalog.max_connections,
    })?)
}

/// A small pool on every configured shard.
pub fn shard_pools(config: &Config) -> anyhow::Result<BTreeMap<ShardId, Database>> {
    let shards = config.database.shard_connections()?;
    anyhow::ensure!(!shards.is_empty(), "database.url is not set");
    shards
        .into_iter()
        .map(|(id, shard)| {
            let db = Database::connect_lazy(&DbSettings {
                url: shard.url.expose_secret().to_owned(),
                max_connections: SHARD_CONNECTIONS,
            })
            .with_context(|| format!("shard {id}"))?;
            Ok((id, db))
        })
        .collect()
}

/// The move use cases over the configured catalog and shards.
pub fn tenant_moves(config: &Config) -> anyhow::Result<TenantMoves> {
    let catalog = catalog(config)?;
    let shards = shard_pools(config)?;
    let ids = Arc::new(UuidV7Ids);
    let deps = MoveDeps {
        directory: Arc::new(PgTenantDirectory::new(&catalog, ids.clone())),
        store: Arc::new(PgMoveStore::new(&catalog)),
        control: Arc::new(PgShardMoveControl::new(shards)),
        mover: Arc::new(NoCopy),
        clock: Arc::new(SystemClock),
        ids,
    };
    Ok(TenantMoves::new(deps, settings(&config.moves)))
}

/// The `tenants.mover` singleton, to run on the catalog's lock pool
/// (`PgSingletonLock::with_pool(catalog.pool())`), leasing moves as `owner`.
#[allow(
    dead_code,
    reason = "registered by the per-shard worker runtime (W2-RUNTIME)"
)]
pub fn mover_task(moves: &TenantMoves, owner: &str) -> MoverTask {
    MoverTask::new(moves.mover(owner), MOVER_INTERVAL)
}

/// The [`TenantMover`] until W2-MOVE-COPY's `PgTenantMover` lands: an empty manifest, which
/// makes a move's checks refuse it (503 `unavailable`), and every call that would touch rows
/// answers 503 `unavailable` too.
#[derive(Debug, Clone, Copy)]
pub struct NoCopy;

fn no_copy() -> AppError {
    super::unavailable_in_build("the tenant copy (PgTenantMover)")
}

#[async_trait]
impl TenantMover for NoCopy {
    fn tables(&self) -> Vec<String> {
        Vec::new()
    }

    async fn copy_table(
        &self,
        _from: &ShardId,
        _to: &ShardId,
        _tenant: TenantId,
        _table: &str,
    ) -> Result<CopiedRows, AppError> {
        Err(no_copy())
    }

    async fn checksum(
        &self,
        _shard: &ShardId,
        _tenant: TenantId,
        _table: &str,
    ) -> Result<TableChecksum, AppError> {
        Err(no_copy())
    }

    async fn advance_sequences(&self, _from: &ShardId, _to: &ShardId) -> Result<(), AppError> {
        Err(no_copy())
    }

    async fn departed(&self, _shard: &ShardId) -> Result<Vec<TenantId>, AppError> {
        // Nothing was copied, so no shard holds a departed tenant's rows.
        Ok(Vec::new())
    }

    async fn purge_departed(
        &self,
        _shard: &ShardId,
        _tenant: TenantId,
        _batch_rows: u32,
    ) -> Result<PurgeProgress, AppError> {
        // Nothing was copied, so nothing is left to purge.
        Ok(PurgeProgress {
            deleted: 0,
            done: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_follow_move_config() {
        let config = MoveConfig {
            max_fenced_seconds: 30,
            drain_timeout_seconds: 7,
            source_retention_hours: 2,
            copy_batch_rows: 500,
        };
        let settings = settings(&config);
        assert_eq!(settings.max_fenced, Duration::from_secs(30));
        assert_eq!(settings.drain_timeout, Duration::from_secs(7));
        assert_eq!(settings.source_retention, Duration::from_hours(2));
        assert_eq!(settings.batch_rows, 500);
        assert_eq!(settings.retry_after, MoveSettings::default().retry_after);
    }

    #[tokio::test]
    async fn without_the_copy_adapter_a_move_cannot_copy() {
        let (s0, s1) = (ShardId::single(), ShardId::parse("s1").unwrap());
        let tenant = TenantId::from_uuid(uuid::Uuid::nil());
        assert_eq!(NoCopy.tables(), Vec::<String>::new());
        let err = NoCopy.advance_sequences(&s0, &s1).await.unwrap_err();
        assert!(err.code().is_unavailable());
        assert!(NoCopy.purge_departed(&s1, tenant, 10).await.unwrap().done);
    }
}
