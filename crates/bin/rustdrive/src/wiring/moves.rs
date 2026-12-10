//! Tenant moves (phase 8, decisions T16 and T18): the catalog, a pool per configured shard, and
//! the move use cases over them, for `rustdrive admin tenant move|move-status|move-abort`
//! ([`tenant_moves`]) and the worker ([`WorkerMoves`]).
//!
//! The rows move through [`PgTenantMover`]: each shard's API pool and a pool on its audit writer
//! credential (`database.shards.<id>.audit_url`, else its `url`). A worker shares one mover, over
//! the node's shard pools, between the `tenants.mover` catalog singleton (on a node with more
//! than one shard; [`WorkerMoves::catalog_runtime`]) and the `tenants.departed_purge`
//! singleton of each shard it serves ([`WorkerMoves::departed_purge`]).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow};
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::tenancy::departed_purge::DepartedPurge;
use rustdrive_application::tenancy::moves::{MoveDeps, MoveSettings, MoverTask, TenantMoves};
use rustdrive_domain::shard::ShardId;
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgShardMoveControl, PgTenantDirectory};
use rustdrive_postgres::moves::{MoverShard, PgTenantMover};
use rustdrive_postgres::{Database, DbSettings, PgSingletonLock};
use secrecy::ExposeSecret;

use crate::config::Config;
use crate::config::MoveConfig;
use crate::wiring::postgres::NodeShards;
use crate::worker::CatalogRuntime;

/// Connections per shard a move uses: its own statements and the copy's (one at a time). Also
/// the size of each shard's audit-credential pool of the mover.
pub const SHARD_CONNECTIONS: u32 = 4;
/// How often the `tenants.mover` singleton looks for claimable moves.
pub const MOVER_INTERVAL: Duration = Duration::from_secs(5);
/// The worker's lock pool on the catalog: the `tenants.mover` lock and one spare.
pub const CATALOG_LOCK_CONNECTIONS: u32 = 2;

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
    let mover = Arc::new(tenant_mover(config, &shards)?);
    Ok(moves_over(config, &catalog, shards, mover))
}

/// The move use cases over `catalog` and `shards`, copying with `mover`.
fn moves_over(
    config: &Config,
    catalog: &CatalogDb,
    shards: BTreeMap<ShardId, Database>,
    mover: Arc<PgTenantMover>,
) -> TenantMoves {
    let ids = Arc::new(UuidV7Ids);
    let deps = MoveDeps {
        directory: Arc::new(PgTenantDirectory::new(catalog, ids.clone())),
        store: Arc::new(PgMoveStore::new(catalog)),
        control: Arc::new(PgShardMoveControl::new(shards)),
        mover,
        clock: Arc::new(SystemClock),
        ids,
    };
    TenantMoves::new(deps, settings(&config.moves))
}

/// A worker's moves (T11, T16, T18): the move use cases over the process's catalog pool and the
/// node's shard pools, with one [`PgTenantMover`] over every configured shard.
pub struct WorkerMoves {
    moves: TenantMoves,
    mover: Arc<PgTenantMover>,
    batch_rows: u32,
}

impl std::fmt::Debug for WorkerMoves {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerMoves").finish_non_exhaustive()
    }
}

impl WorkerMoves {
    /// The moves of the node's shards: no connection until a move or a purge runs.
    pub fn new(config: &Config, shards: &NodeShards) -> anyhow::Result<Self> {
        let pools: BTreeMap<ShardId, Database> = shards
            .shards()
            .iter()
            .map(|shard| (shard.id().clone(), shard.db.clone()))
            .collect();
        let copier = Arc::new(tenant_mover(config, &pools)?);
        let moves = moves_over(config, shards.catalog_db(), pools, copier.clone());
        Ok(Self {
            moves,
            mover: copier,
            batch_rows: config.moves.copy_batch_rows,
        })
    }

    /// The `tenants.departed_purge` singleton of `shard` (T18), to run on that shard's lock.
    pub fn departed_purge(&self, shard: &ShardId) -> Arc<dyn SingletonTask> {
        Arc::new(DepartedPurge::new(
            self.mover.clone(),
            shard.clone(),
            self.batch_rows,
        ))
    }

    /// The installation-wide singletons on a lock pool of their own on the catalog: the
    /// `tenants.mover` (T16), leasing moves as `owner`. `None` on a node with one shard, where
    /// no tenant has another shard to move to.
    pub fn catalog_runtime(
        &self,
        config: &Config,
        shards: &NodeShards,
        owner: &str,
    ) -> anyhow::Result<Option<CatalogRuntime>> {
        if shards.catalog().is_none() {
            return Ok(None);
        }
        let pool = super::postgres::catalog_sized(config, CATALOG_LOCK_CONNECTIONS)?;
        let mover: Arc<dyn SingletonTask> = Arc::new(mover_task(&self.moves, owner));
        Ok(Some(CatalogRuntime {
            lock: Arc::new(PgSingletonLock::with_pool(pool.pool().clone())),
            tasks: vec![mover],
        }))
    }
}

/// The copy over `shards` (their API pools), with a pool on each shard's audit writer
/// credential, and `move.source_retention_hours`.
pub fn tenant_mover(
    config: &Config,
    shards: &BTreeMap<ShardId, Database>,
) -> anyhow::Result<PgTenantMover> {
    let connections = config.database.shard_connections()?;
    let mut movers = BTreeMap::new();
    for (id, db) in shards {
        let conn = connections
            .get(id)
            .ok_or_else(|| anyhow!("shard {id} is not configured"))?;
        let audit = Database::connect_lazy(&DbSettings {
            url: conn.audit_url().to_owned(),
            max_connections: SHARD_CONNECTIONS,
        })
        .with_context(|| format!("shard {id} audit writer"))?;
        let shard = MoverShard {
            api: db.pool().clone(),
            audit: audit.pool().clone(),
        };
        movers.insert(id.clone(), shard);
    }
    let retention = Duration::from_hours(config.moves.source_retention_hours);
    Ok(PgTenantMover::new(movers, retention))
}

/// The `tenants.mover` singleton, to run on the catalog's lock pool, leasing moves as `owner`.
pub fn mover_task(moves: &TenantMoves, owner: &str) -> MoverTask {
    MoverTask::new(moves.mover(owner), MOVER_INTERVAL)
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ports::tenant_mover::TenantMover;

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

    /// The CLI's moves copy through `PgTenantMover`: a manifest, and a shard each (no
    /// connection until a move runs).
    #[tokio::test]
    async fn moves_copy_through_the_postgres_mover_of_every_shard() {
        let mut config = Config::default();
        for id in ["s0", "s1"] {
            let shard = crate::config::ShardConfig {
                url: Some(secrecy::SecretString::from(
                    "postgres://rd:pw@127.0.0.1:1/rd",
                )),
                ..crate::config::ShardConfig::default()
            };
            config.database.shards.insert(id.into(), shard);
        }
        let pools = shard_pools(&config).unwrap();
        let mover = tenant_mover(&config, &pools).unwrap();
        assert!(mover.tables().iter().any(|t| t == "tenants"));
        let mut unknown = pools.clone();
        let s9 = ShardId::parse("s9").unwrap();
        unknown.insert(s9, pools[&ShardId::single()].clone());
        assert!(
            tenant_mover(&config, &unknown).is_err(),
            "s9 is not configured"
        );
    }

    fn sharded(ids: &[&str]) -> Config {
        let mut config = Config::default();
        for id in ids {
            let shard = crate::config::ShardConfig {
                url: Some(format!("postgres://rd:pw@127.0.0.1:1/{id}").into()),
                ..crate::config::ShardConfig::default()
            };
            config.database.shards.insert((*id).into(), shard);
        }
        config
    }

    /// A worker runs `tenants.mover` on the catalog's lock only where a tenant has another
    /// shard to move to, and a departed purge bound to each shard it serves (T11, T18).
    #[tokio::test]
    async fn a_worker_runs_the_mover_with_several_shards_and_a_purge_per_shard() {
        let config = sharded(&["s0"]);
        let shards = NodeShards::open(&config).unwrap();
        let moves = WorkerMoves::new(&config, &shards).unwrap();
        let none = moves.catalog_runtime(&config, &shards, "w1").unwrap();
        assert!(none.is_none(), "one shard: nothing to move");
        assert_eq!(
            moves.departed_purge(&ShardId::single()).name(),
            DepartedPurge::NAME
        );

        let config = sharded(&["s0", "s1"]);
        let shards = NodeShards::open(&config).unwrap();
        let moves = WorkerMoves::new(&config, &shards).unwrap();
        let catalog = moves.catalog_runtime(&config, &shards, "w1").unwrap();
        let names: Vec<String> = catalog
            .expect("two shards: the mover runs")
            .tasks
            .iter()
            .map(|t| t.name().to_owned())
            .collect();
        assert_eq!(names, [MoverTask::NAME]);
        assert_eq!(mover_task(&moves.moves, "w1").interval(), MOVER_INTERVAL);
    }
}
