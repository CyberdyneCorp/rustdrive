//! Tenant moves (phase 8, decisions T16 and T18): the catalog, a pool per configured shard, and
//! the move use cases over them, for `rustdrive admin tenant move|move-status|move-abort`
//! ([`tenant_moves`]) and the worker ([`WorkerMoves`]).
//!
//! The rows move through [`PgTenantMover`]: each shard's API pool and a pool on its audit writer
//! credential (`database.shards.<id>.audit_url`, else its `url`). A worker shares one mover, over
//! the node's shard pools, between the `tenants.mover` catalog singleton (on a node with more
//! than one shard; [`WorkerMoves::catalog_runtime`]) and the `tenants.departed_purge`
//! singleton of each shard it serves ([`WorkerMoves::departed_purge`]); with more than one
//! shard, also each served shard's `moves.replication_janitor` (phase 9, L11;
//! [`WorkerMoves::replication_janitor`]), over the moves' replicator and catalog.
//! `rustdrive migrate --abort-online-moves` aborts moves through [`online_move_abort`] (L9).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow};
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::tenant_moves::MoveStore;
use rustdrive_application::ports::tenant_replicator::TenantReplicator;
use rustdrive_application::tenancy::departed_purge::DepartedPurge;
use rustdrive_application::tenancy::moves::{
    MoveDeps, MoveSettings, MoverTask, OnlineSettings, TenantMoves,
};
use rustdrive_application::tenancy::replication_janitor::{OnlineMoveAbort, ReplicationJanitor};
use rustdrive_domain::shard::ShardId;
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgShardMoveControl, PgTenantDirectory};
use rustdrive_postgres::moves::{
    MoverShard, PgMoveVerifier, PgTenantMover, PgTenantReplicator, ReplicationShard,
    ReplicatorSettings,
};
use rustdrive_postgres::{Database, DbSettings, PgSingletonLock};
use secrecy::ExposeSecret;

use crate::config::{AuthzBackend, Config, MoveConfig, OnlineMoveConfig};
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
        online: online_settings(&config.online),
        ..MoveSettings::default()
    }
}

/// The online move's settings of `move.online.*` (phase 9).
pub fn online_settings(config: &OnlineMoveConfig) -> OnlineSettings {
    OnlineSettings {
        fence_max_lag_bytes: config.fence_max_lag_bytes,
        fence_max_lag: Duration::from_millis(config.fence_max_lag_ms),
        fence_stable_samples: config.fence_stable_samples,
        fence_lock_timeout: Duration::from_millis(config.fence_lock_timeout_ms),
        max_fence: Duration::from_secs(config.max_fence_seconds),
        max_fence_attempts: config.max_fence_attempts,
        max_sync: Duration::from_hours(config.max_sync_hours),
        max_retained_wal_fraction: config.max_retained_wal_fraction,
        max_per_source_shard: config.max_per_source_shard,
        max_per_destination_shard: config.max_per_destination_shard,
        verify_chunk_rows: config.verify_chunk_rows,
        post_verify_timeout: Duration::from_secs(config.post_verify_timeout_seconds),
        ..OnlineSettings::default()
    }
}

/// The online move's replication: logical replication between the configured shards
/// (`PgTenantReplicator`), each through its `move_admin_url` (its `url` when unset) and reached
/// as a source through its `replication_url`. A shard without `replication_url` fails the
/// probe, so `--mode auto` moves its tenants fenced and `--mode online` refuses. Slot failover
/// (`failover = true`) stays off until the deployment synchronizes slots to its standbys.
pub fn replicator(config: &Config) -> anyhow::Result<Arc<dyn TenantReplicator>> {
    let shards = config
        .database
        .shard_connections()?
        .into_iter()
        .map(|(id, shard)| {
            let replication_url = shard
                .replication_url
                .as_ref()
                .map(|url| url.expose_secret().to_owned());
            let shard_db = ReplicationShard::connect_lazy(shard.move_admin_url(), replication_url)
                .map_err(|err| anyhow!("database.shards.{id}: {err}"))?;
            Ok((id, shard_db))
        })
        .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
    let settings = ReplicatorSettings {
        allow_insecure_transport: config.moves.online.allow_insecure_transport,
        failover: false,
    };
    Ok(Arc::new(PgTenantReplicator::new(shards, settings)))
}

/// The catalog's pool, as every other role finds it ([`super::postgres::catalog`]).
pub fn catalog(config: &Config) -> anyhow::Result<CatalogDb> {
    super::postgres::catalog(config)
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
    Ok(cli_moves(config)?.0)
}

/// The move use cases, with their catalog store and replicator.
fn cli_moves(config: &Config) -> anyhow::Result<(TenantMoves, MoveDeps)> {
    let catalog = catalog(config)?;
    let shards = shard_pools(config)?;
    let mover = Arc::new(tenant_mover(config, &shards)?);
    let deps = deps_over(config, &catalog, shards, mover)?;
    Ok((
        TenantMoves::new(deps.clone(), settings(&config.moves)),
        deps,
    ))
}

/// How long `rustdrive migrate --abort-online-moves` waits for one move to abort.
pub const ABORT_TIMEOUT: Duration = Duration::from_mins(10);

/// `rustdrive migrate --abort-online-moves` (L9): aborts the online moves each shard records
/// through the move state machine, leasing them as a `migrate` owner of this process.
pub fn online_move_abort(config: &Config) -> anyhow::Result<OnlineMoveAbort> {
    let (moves, deps) = cli_moves(config)?;
    let runner = moves.mover(TenantMoves::owner_id("migrate"));
    Ok(OnlineMoveAbort::new(
        deps.replicator,
        deps.store,
        runner,
        moves.settings().poll,
        ABORT_TIMEOUT,
    ))
}

/// What a move talks to over `catalog` and `shards`, copying with `mover`.
fn deps_over(
    config: &Config,
    catalog: &CatalogDb,
    shards: BTreeMap<ShardId, Database>,
    mover: Arc<PgTenantMover>,
) -> anyhow::Result<MoveDeps> {
    let ids = Arc::new(UuidV7Ids);
    let api_pools = shards
        .iter()
        .map(|(id, db)| (id.clone(), db.pool().clone()))
        .collect();
    Ok(MoveDeps {
        directory: Arc::new(PgTenantDirectory::new(catalog, ids.clone())),
        store: Arc::new(PgMoveStore::new(catalog)),
        control: Arc::new(control(config, shards)),
        mover,
        replicator: replicator(config)?,
        verifier: Arc::new(PgMoveVerifier::new(api_pools)),
        clock: Arc::new(SystemClock),
        ids,
    })
}

/// The move's statements on `shards`. Without a graph no relay delivers the relationship
/// outbox, so the drain does not wait for it and the copy carries its pending entries.
fn control(config: &Config, shards: BTreeMap<ShardId, Database>) -> PgShardMoveControl {
    let control = PgShardMoveControl::new(shards);
    match config.authz.backend {
        AuthzBackend::Pyloros => control,
        AuthzBackend::Postgres => control.without_outbox_relay(),
    }
}

/// A worker's moves (T11, T16, T18): the move use cases over the process's catalog pool and the
/// node's shard pools, with one [`PgTenantMover`] over every configured shard.
pub struct WorkerMoves {
    moves: TenantMoves,
    mover: Arc<PgTenantMover>,
    batch_rows: u32,
    /// The moves' replicator, for the janitors.
    replicator: Arc<dyn TenantReplicator>,
    /// The catalog's moves, for the janitors and the purge's source holds (L11, L15).
    store: Arc<dyn MoveStore>,
    /// More than one shard: tenants move, so replication objects can be left.
    sharded: bool,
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
        let deps = deps_over(config, shards.catalog_db(), pools, copier.clone())?;
        Ok(Self {
            replicator: deps.replicator.clone(),
            store: deps.store.clone(),
            moves: TenantMoves::new(deps, settings(&config.moves)),
            mover: copier,
            batch_rows: config.moves.copy_batch_rows,
            sharded: shards.catalog().is_some(),
        })
    }

    /// The `moves.replication_janitor` singleton of `shard` (L11), to run on that shard's
    /// lock. `None` on a node with one shard, where no tenant moves.
    pub fn replication_janitor(&self, shard: &ShardId) -> Option<Arc<dyn SingletonTask>> {
        self.sharded.then(|| {
            Arc::new(ReplicationJanitor::new(
                self.replicator.clone(),
                self.store.clone(),
                Arc::new(SystemClock),
                shard.clone(),
            )) as Arc<dyn SingletonTask>
        })
    }

    /// The `tenants.departed_purge` singleton of `shard` (T18), to run on that shard's lock;
    /// it leaves the rows a move holds after a failed verification (phase 9, L15).
    pub fn departed_purge(&self, shard: &ShardId) -> Arc<dyn SingletonTask> {
        let purge = DepartedPurge::new(self.mover.clone(), shard.clone(), self.batch_rows);
        Arc::new(purge.holding_sources(self.store.clone()))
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
    use crate::wiring::postgres::ExpectedIdentity;

    #[test]
    fn the_settings_follow_move_config() {
        let config = MoveConfig {
            max_fenced_seconds: 30,
            drain_timeout_seconds: 7,
            source_retention_hours: 2,
            copy_batch_rows: 500,
            ..MoveConfig::default()
        };
        let settings = settings(&config);
        assert_eq!(settings.max_fenced, Duration::from_secs(30));
        assert_eq!(settings.drain_timeout, Duration::from_secs(7));
        assert_eq!(settings.source_retention, Duration::from_hours(2));
        assert_eq!(settings.batch_rows, 500);
        assert_eq!(settings.retry_after, MoveSettings::default().retry_after);
    }

    #[test]
    fn the_online_settings_follow_move_online_config() {
        let config = OnlineMoveConfig {
            fence_max_lag_bytes: 1024,
            fence_max_lag_ms: 250,
            fence_stable_samples: 5,
            fence_lock_timeout_ms: 200,
            max_fence_seconds: 4,
            max_fence_attempts: 2,
            max_sync_hours: 6,
            max_retained_wal_fraction: 0.25,
            max_per_source_shard: 2,
            max_per_destination_shard: 3,
            verify_chunk_rows: 500,
            post_verify_timeout_seconds: 120,
            ..OnlineMoveConfig::default()
        };
        let online = online_settings(&config);
        assert_eq!(online.fence_max_lag_bytes, 1024);
        assert_eq!(online.fence_max_lag, Duration::from_millis(250));
        assert_eq!(online.fence_stable_samples, 5);
        assert_eq!(online.fence_lock_timeout, Duration::from_millis(200));
        assert_eq!(online.max_fence, Duration::from_secs(4));
        assert_eq!(online.max_fence_attempts, 2);
        assert_eq!(online.max_sync, Duration::from_hours(6));
        assert!((online.max_retained_wal_fraction - 0.25).abs() < f64::EPSILON);
        assert_eq!(
            (
                online.max_per_source_shard,
                online.max_per_destination_shard
            ),
            (2, 3)
        );
        assert_eq!(online.verify_chunk_rows, 500);
        assert_eq!(online.post_verify_timeout, Duration::from_secs(120));
        assert_eq!(
            online_settings(&OnlineMoveConfig::default()),
            OnlineSettings::default(),
            "the defaults agree"
        );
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

    /// Only a relay with a graph to deliver to drains the outbox; without one (the default
    /// backend) the drain does not wait for it (the copy carries the backlog).
    #[tokio::test]
    async fn the_drain_waits_for_the_outbox_only_with_a_relay() {
        let mut config = sharded(&["s0", "s1"]);
        let shards = shard_pools(&config).unwrap();
        let postgres = format!("{:?}", control(&config, shards.clone()));
        assert!(postgres.contains("relay: false"), "{postgres}");
        config.authz.backend = AuthzBackend::Pyloros;
        let pyloros = format!("{:?}", control(&config, shards));
        assert!(pyloros.contains("relay: true"), "{pyloros}");
    }

    /// The CLI's moves find the catalog where the worker does: without `database.catalog.url`
    /// and without a shard `s0`, in the first shard's database.
    #[tokio::test]
    async fn the_cli_finds_the_catalog_where_the_worker_does() {
        let config = sharded(&["s1", "s2"]);
        let url = |db: &CatalogDb| {
            let options = db.pool().connect_options();
            options.get_database().map(str::to_owned)
        };
        let cli = catalog(&config).unwrap();
        let worker =
            super::super::postgres::catalog_sized(&config, CATALOG_LOCK_CONNECTIONS).unwrap();
        assert_eq!(url(&cli), Some("s1".into()));
        assert_eq!(url(&cli), url(&worker));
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

    /// A worker runs `tenants.mover` on the catalog's lock and a replication janitor per shard
    /// only where a tenant has another shard to move to, and a departed purge bound to each
    /// shard it serves (T11, T18, L11).
    #[tokio::test]
    async fn a_worker_runs_the_mover_with_several_shards_and_a_purge_per_shard() {
        let config = sharded(&["s0"]);
        let shards = NodeShards::open(&config, ExpectedIdentity::Unchecked).unwrap();
        let moves = WorkerMoves::new(&config, &shards).unwrap();
        let none = moves.catalog_runtime(&config, &shards, "w1").unwrap();
        assert!(none.is_none(), "one shard: nothing to move");
        let janitor = moves.replication_janitor(&ShardId::single());
        assert!(janitor.is_none(), "one shard: no replication");
        assert_eq!(
            moves.departed_purge(&ShardId::single()).name(),
            DepartedPurge::NAME
        );

        let config = sharded(&["s0", "s1"]);
        let shards = NodeShards::open(&config, ExpectedIdentity::Unchecked).unwrap();
        let moves = WorkerMoves::new(&config, &shards).unwrap();
        let catalog = moves.catalog_runtime(&config, &shards, "w1").unwrap();
        let names: Vec<String> = catalog
            .expect("two shards: the mover runs")
            .tasks
            .iter()
            .map(|t| t.name().to_owned())
            .collect();
        assert_eq!(names, [MoverTask::NAME]);
        let janitor = moves.replication_janitor(&ShardId::single()).unwrap();
        assert_eq!(janitor.name(), ReplicationJanitor::NAME);
        assert_eq!(mover_task(&moves.moves, "w1").interval(), MOVER_INTERVAL);
    }
}
