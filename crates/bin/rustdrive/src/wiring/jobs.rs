//! The worker role's job runner, handler registry and singleton lock, built once per served
//! shard (phase 8, T11; `crate::worker::ShardRuntime`).
//!
//! Streams that add a job kind or a singleton task register it in [`register`], one line each:
//! `registry.register(Arc::new(PurgeHandler::new(..)), 1)?;` or
//! `registry.register_singleton(Arc::new(LockSweep::new(..)))?;`. The second argument is the
//! kind's default cluster-wide cap on running jobs; `jobs.kinds.<kind>` in the configuration
//! overrides it and the kind's maximum attempts (`jobs.max_attempts` by default).

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::jobs::metrics::{self, QueueGauges};
use rustdrive_application::jobs::{Backoff, JobRegistry, JobRunner, KindOverrides, WorkerSettings};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::{BlobStore, Clock, SingletonLock};
use rustdrive_application::retention::AutomaticDeletion;
use rustdrive_application::usecases::changes::purge::EventPurge;
use rustdrive_application::usecases::keys::RotationJob;
use rustdrive_application::usecases::upload::UploadExpiry;
// Phase 4a.
use rustdrive_application::usecases::dav_locks::LockSweep;
use rustdrive_application::usecases::s3_multipart::MultipartExpiry;
use rustdrive_postgres::catalog::CatalogDb;
use rustdrive_postgres::{Database, PgSingletonLock};
use secrecy::ExposeSecret;

use super::postgres::{NodeShards, ServedShard};
use crate::admin;
use crate::config::{Config, JobsConfig, ShardConnection};
use crate::worker::LoopSettings;

/// Every job kind and singleton task this build runs on the shard `db`, with the configured
/// limits; the ports that live in the catalog use the process's pool `catalog`
/// (`NodeShards::catalog_db`), so a worker opens one catalog pool whatever it serves. The jobs
/// that delete for good on their own ask `automatic` first ([`super::retention::automatic`]).
pub fn registry(
    config: &Config,
    db: &Database,
    catalog: &CatalogDb,
    automatic: &Arc<AutomaticDeletion>,
) -> anyhow::Result<JobRegistry> {
    let mut registry = JobRegistry::with_max_attempts(config.jobs.max_attempts)?;
    register(&mut registry, config, db, catalog, automatic)?;
    apply_overrides(&mut registry, &config.jobs)?;
    Ok(registry)
}

/// Registers every job handler and singleton task (one line per kind or task).
fn register(
    registry: &mut JobRegistry,
    config: &Config,
    db: &Database,
    catalog: &CatalogDb,
    automatic: &Arc<AutomaticDeletion>,
) -> anyhow::Result<()> {
    let settings = config.app_settings();
    super::retention::register(registry, config, db, automatic)?;
    let uow = super::postgres::unit_of_work(db);
    let blobs: Arc<dyn BlobStore> = Arc::new(super::blob::blob_store(config)?);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    registry.register_singleton(Arc::new(UploadExpiry::new(uow, blobs, clock)))?;
    registry.register_singleton(Arc::new(EventPurge::new(
        super::postgres::unit_of_work(db),
        Arc::new(SystemClock),
        settings.event_retention,
    )))?;
    registry.register(
        Arc::new(RotationJob::new(admin::keys::manager(config, db))),
        2,
    )?;
    super::outbox::register(registry, config, db)?;
    registry.register(
        Arc::new(super::virus_scan::job(config, db)?),
        super::virus_scan::MAX_RUNNING_SCANS,
    )?;
    registry.register_singleton(Arc::new(super::virus_scan::sweep(config, db)))?;
    // Phase 4a: protocol cleanup. Both are singletons, not job kinds: nothing enqueues them.
    registry.register_singleton(Arc::new(MultipartExpiry::new(
        super::postgres::unit_of_work(db),
        Arc::new(super::blob::blob_store(config)?),
        Arc::new(SystemClock),
    )))?;
    registry.register_singleton(Arc::new(LockSweep::new(
        super::postgres::unit_of_work(db),
        Arc::new(SystemClock),
    )))?;
    // Phase 5: each stream fills its own wiring file.
    super::webhooks::register(registry, config, db)?;
    super::hooks::register(registry, config, db, catalog)?;
    // Phase 6: each stream fills its own wiring file.
    super::ipfs::register(registry, config, db)?;
    super::arweave::register(registry, config, db)?;
    super::sites::register(registry, config, db)?;
    super::anchoring::register(registry, config, db)?;
    // Phase 7: each stream fills its own wiring file.
    super::blob_gc::register(registry, config, db, automatic)?;
    super::audit_verify::register(registry, config, db)?;
    // Quotas (change quotas-usage-metering, group 3).
    super::quotas::register(registry, config, db)?;
    // Thumbnails (change thumbnails-previews, group 3).
    super::thumbnails::register(registry, config, db)?;
    // AI insights (change ai-metadata-pipeline, group 3).
    super::ai::register(registry, config, db)?;
    Ok(())
}

/// Applies `jobs.kinds.<kind>`; a kind no handler is registered for is a configuration error.
fn apply_overrides(registry: &mut JobRegistry, jobs: &JobsConfig) -> anyhow::Result<()> {
    for (kind, limits) in &jobs.kinds {
        let overrides = KindOverrides {
            max_running: limits.max_running,
            max_attempts: limits.max_attempts,
        };
        registry
            .override_kind(kind, overrides)
            .map_err(|e| anyhow::anyhow!("jobs.kinds.{kind}: {}", e.detail()))?;
    }
    Ok(())
}

pub fn runner(
    config: &Config,
    db: &Database,
    catalog: &CatalogDb,
    automatic: &Arc<AutomaticDeletion>,
) -> anyhow::Result<JobRunner> {
    Ok(JobRunner::new(
        super::postgres::unit_of_work(db),
        Arc::new(SystemClock),
        Arc::new(registry(config, db, catalog, automatic)?),
        WorkerSettings {
            worker_id: worker_id(),
            lease: Duration::from_secs(config.jobs.lease_seconds.max(1)),
            backoff: Backoff::default(),
        },
    ))
}

/// The worker's metrics of the shard `runner` works (phase 7, S12): the outcome counters of
/// its kinds and the webhook counters at 0, and the queue gauges of the shard's queue (`db`),
/// refreshed by the metrics scrape (one grouped query at most every 15 s). Each series carries
/// the runner's `shard` label (phase 8, T22).
pub fn export_metrics(runner: &JobRunner, db: &Database) {
    let kinds: Vec<String> = runner
        .registry()
        .limits()
        .into_iter()
        .map(|l| l.kind)
        .collect();
    metrics::register_kinds(kinds.iter().map(String::as_str), runner.shard());
    rustdrive_application::metrics::register_webhooks();
    let mut gauges = QueueGauges::new(
        super::postgres::unit_of_work(db),
        Arc::new(SystemClock),
        kinds,
    );
    if let Some(shard) = runner.shard() {
        gauges = gauges.with_shard(shard.clone());
    }
    rustdrive_http::metrics::on_scrape(move || {
        let gauges = gauges.clone();
        Box::pin(async move {
            if let Err(err) = gauges.refresh().await {
                tracing::warn!(error = ?err, "refreshing the job queue metrics failed");
            }
        })
    });
}

/// Locks a shard's lock pool holds besides the registry's singletons: the departed purge
/// (`tenants.departed_purge`), the replication janitor (`moves.replication_janitor`, with
/// several shards), the audit writer's `audit.writer` (held by the node that leads it) and one
/// spare.
pub const LOCK_HEADROOM: usize = 4;

/// Connections a node opens on each shard outside its pools: the event bus's `LISTEN`
/// connection (one per process and database) and a readiness check's short-lived one.
pub const UNPOOLED_CONNECTIONS: u32 = 2;

/// A worker node's database connections at most: the connection budget of
/// `docs/ops/sharding/runtime.md` (phase 8, T11). For every shard the node opens, its work
/// pool, its replica pool when it has one, the mover's audit-credential pool, the `LISTEN`
/// connection and a readiness check's; for every shard it serves, its lock pool and its audit
/// writer's pool; and once per node the catalog pool, which every shard's ports share, and,
/// with more than one shard, the catalog lock pool of `tenants.mover`. Pools are lazy, so this
/// is what the node can reach under load, not what it opens at start.
pub fn worker_connections(config: &Config, shards: &NodeShards) -> u32 {
    let opened: u32 = shards.shards().iter().map(|s| opened(&s.conn)).sum();
    let served: u32 = shards
        .for_worker(config)
        .iter()
        .map(|s| s.conn.lock_connections + super::audit::WRITER_CONNECTIONS)
        .sum();
    let catalog_locks = match shards.catalog() {
        Some(_) => super::moves::CATALOG_LOCK_CONNECTIONS,
        None => 0,
    };
    opened + served + config.database.catalog_connection().max_connections + catalog_locks
}

/// The pools a node opens on `shard` whatever it serves of it.
fn opened(shard: &ShardConnection) -> u32 {
    let replica = shard
        .replica_url
        .as_ref()
        .map_or(0, |_| shard.max_connections);
    shard.max_connections + replica + super::moves::SHARD_CONNECTIONS + UNPOOLED_CONNECTIONS
}

/// `shard`'s singleton locks, on a pool of its own of `lock_connections` (phase 7, S3c): each
/// lock a node leads keeps one of its connections, so leading never takes a job slot's or a
/// request's connection, and job slots never delay a takeover. The locks live in the shard's
/// database, so each shard elects its own holders under the same names (phase 8, T11).
/// Refuses a pool too small to lead the `registered` singletons of the registry at once plus [`LOCK_HEADROOM`]: a starved
/// lock shows only as tick warnings. Returns the pool too, for its metrics. The pool checks the
/// shard's identity like its request pool (T13): no lock is taken in another shard's database.
pub fn singleton_lock(
    config: &Config,
    shard: &ServedShard,
    registered: usize,
) -> anyhow::Result<(Arc<dyn SingletonLock>, Database)> {
    let size = shard.conn.lock_connections;
    let needed = registered + LOCK_HEADROOM;
    if usize::try_from(size).is_ok_and(|size| size < needed) {
        let key = shard_key(config, &shard.conn, "lock_connections");
        anyhow::bail!(
            "{key} = {size} is below the {registered} registered singletons plus \
             {LOCK_HEADROOM} (departed purge, replication janitor, audit writer, one spare); set \
             it to at least \
             {needed}"
        );
    }
    let pool = shard.connect(shard.conn.url.expose_secret(), size)?;
    let lock = Arc::new(PgSingletonLock::with_pool(pool.pool().clone()));
    Ok((lock, pool))
}

/// The key of `field` of `shard`'s settings, for messages: `database.<field>` in the
/// single-database form, else `database.shards.<id>.<field>`.
fn shard_key(config: &Config, shard: &ShardConnection, field: &str) -> String {
    if config.database.uses_shards() {
        format!("database.shards.{}.{field}", shard.id)
    } else {
        format!("database.{field}")
    }
}

pub fn loop_settings(config: &Config) -> LoopSettings {
    LoopSettings {
        concurrency: usize::try_from(config.jobs.concurrency).unwrap_or(1),
        poll_interval: Duration::from_millis(config.jobs.poll_interval_ms),
    }
}

/// `host:pid:start-time`, unique per worker process; recorded as the holder of leased jobs.
fn worker_id() -> String {
    let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "worker".into());
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    format!("{host}:{}:{started}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wiring::postgres::{ExpectedIdentity, NodeShards};
    use rustdrive_application::usecases::tree::TrashPurge;
    use rustdrive_application::usecases::virus_scan::QuarantineSweep;

    /// A worker's config: the worker role needs the `blob.*` settings (upload expiry cleans
    /// staging objects), so registration fails without them.
    fn worker_config() -> Config {
        let mut config = Config::default();
        config.blob.endpoint = Some("http://127.0.0.1:9".into());
        config.blob.allow_http = true;
        config.blob.access_key_id = Some("test".into());
        config.blob.secret_access_key = Some("test".to_owned().into());
        config
    }

    /// The registry of `db`, with a switch of its own.
    fn registry(
        config: &Config,
        db: &Database,
        catalog: &CatalogDb,
    ) -> anyhow::Result<JobRegistry> {
        let automatic = crate::wiring::retention::automatic(config, db);
        super::registry(config, db, catalog, &automatic)
    }

    #[tokio::test]
    async fn registration_needs_the_blob_settings() {
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let err = registry(&Config::default(), &db, &CatalogDb::within(&db)).unwrap_err();
        assert!(err.to_string().contains("blob.endpoint"), "{err}");
    }

    #[tokio::test]
    async fn the_event_purge_runs_as_a_singleton() {
        let config = worker_config();
        let db = rustdrive_postgres::Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://localhost/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let registry = registry(&config, &db, &CatalogDb::within(&db)).unwrap();
        let names: Vec<_> = registry
            .singletons()
            .iter()
            .map(|t| t.name().to_owned())
            .collect();
        assert!(names.contains(&"changes.purge".to_owned()), "{names:?}");
    }

    #[tokio::test]
    async fn the_protocol_cleanups_run_as_singletons() {
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://localhost/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let registry = registry(&worker_config(), &db, &CatalogDb::within(&db)).unwrap();
        let names: Vec<_> = registry
            .singletons()
            .iter()
            .map(|t| t.name().to_owned())
            .collect();
        for name in [MultipartExpiry::NAME, LockSweep::NAME] {
            assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
        }
    }

    /// A leading singleton keeps its connection, so a default lock pool smaller than the
    /// singletons starves a takeover, and a work pool smaller than the job slots starves the
    /// worker (and `/readyz`) at startup (S3c). Counts every phase-6 and phase-7 singleton.
    #[tokio::test]
    async fn the_default_pools_fit_every_singleton_and_the_job_slots() {
        let config = worker_config();
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://localhost/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        // The largest set: a ReBAC backend adds the outbox relay.
        let registry = registry(&rebac_worker_config(), &db, &CatalogDb::within(&db)).unwrap();
        let names: Vec<&str> = registry.singletons().iter().map(|t| t.name()).collect();
        for name in [
            "ipfs.orphan_sweep",
            "audit.anchor_scan",
            "quotas.plan_sync",
            "usage.reconcile",
            "versions.prune",
            "confirmations.purge",
            "rebac.outbox_relay",
        ] {
            assert!(names.contains(&name), "{name}: {names:?}");
        }
        let needed = u32::try_from(names.len() + LOCK_HEADROOM).unwrap();
        assert!(
            config.database.lock_connections >= needed,
            "{} singletons + {LOCK_HEADROOM} > {}",
            names.len(),
            config.database.lock_connections
        );
        // The `LISTEN` connection, the audit writer's tick and a request or two.
        let headroom = 4;
        assert!(
            config.database.max_connections >= config.jobs.concurrency + headroom,
            "{} job slots + {headroom} > {}",
            config.jobs.concurrency,
            config.database.max_connections
        );
    }

    #[tokio::test]
    async fn the_gc_singletons_are_registered_and_tick_with_gc_off() {
        use rustdrive_application::content::gc::{BlobGc, BlobReconcile};
        use rustdrive_application::fakes::FakeSingletonLock;
        use rustdrive_application::jobs::{SingletonRunner, Step};

        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://localhost/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        // With `gc.mode = "off"` the GC singletons tick without touching the database.
        let mut config = worker_config();
        config.gc.mode = crate::config::gc::GcMode::Off;
        let registry = registry(&config, &db, &CatalogDb::within(&db)).unwrap();
        let expected = [
            (BlobGc::NAME, Duration::from_mins(5)),
            (BlobReconcile::NAME, Duration::from_hours(6)),
        ];
        let lock = Arc::new(FakeSingletonLock::default());
        for (name, interval) in expected {
            let task = registry
                .singletons()
                .iter()
                .find(|t| t.name() == name)
                .unwrap_or_else(|| panic!("{name} is not registered"))
                .clone();
            assert_eq!(task.interval(), interval, "{name}");
            let mut runner = SingletonRunner::new(lock.clone(), task);
            assert_eq!(runner.step().await.unwrap(), Step::Ran, "{name}");
            runner.release().await.unwrap();
        }
    }

    /// Each shard of `config`, by ID, with pools checking `expected`.
    fn shards(config: &Config, expected: ExpectedIdentity) -> Vec<ServedShard> {
        NodeShards::open(config, expected)
            .unwrap()
            .shards()
            .to_vec()
    }

    /// The connection budget counts the catalog pool once per node, whatever the number of
    /// shards, and the catalog lock pool only where `tenants.mover` runs (several shards).
    #[tokio::test]
    async fn the_connection_budget_counts_the_catalog_pool_once() {
        use crate::config::ShardConfig;
        let mut config = worker_config();
        config.database.url = Some("postgres://127.0.0.1:1/unused".to_owned().into());
        let one = NodeShards::open(&config, ExpectedIdentity::Unchecked).unwrap();
        let db = &config.database;
        // Work, lock, audit writer and mover pools, the `LISTEN` and readiness connections.
        let shard = db.max_connections + db.lock_connections + 2 + 4 + 2;
        let catalog = db.catalog_connection().max_connections;
        assert_eq!(worker_connections(&config, &one), shard + catalog);

        config.database.url = None;
        for id in ["s0", "s1"] {
            let shard = ShardConfig {
                url: Some(format!("postgres://127.0.0.1:1/{id}").into()),
                ..ShardConfig::default()
            };
            config.database.shards.insert(id.into(), shard);
        }
        config.database.catalog.max_connections = 5;
        let two = NodeShards::open(&config, ExpectedIdentity::Unchecked).unwrap();
        assert_eq!(worker_connections(&config, &two), 2 * shard + 5 + 2);

        // A worker serving s1 only still opens s0's work pool (routing, the mover), but neither
        // its lock pool nor its audit writer.
        config.worker.shards = vec!["s1".into()];
        let lock_and_writer = config.database.shards["s0"].lock_connections + 2;
        assert_eq!(
            worker_connections(&config, &two),
            2 * shard + 5 + 2 - lock_and_writer
        );
    }

    /// Every shard's registry uses the process's catalog pool and never opens one of its own,
    /// so a worker holds one catalog pool whatever number of shards it serves (the budget
    /// above counts it once).
    #[tokio::test]
    async fn the_registry_uses_the_process_catalog_pool() {
        let mut config = worker_config();
        config.database.url = Some("postgres://127.0.0.1:1/unused".to_owned().into());
        config.database.catalog.url = Some("not a database url".to_owned().into());
        assert!(
            crate::wiring::postgres::catalog(&config).is_err(),
            "opening a catalog pool of its own would fail"
        );
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        registry(&config, &db, &CatalogDb::within(&db)).unwrap();
    }

    /// A lock pool smaller than the registered singletons would leave some of them starved
    /// with only tick warnings to show for it, so the worker refuses to start.
    #[tokio::test]
    async fn a_lock_pool_below_the_singletons_refuses_to_start() {
        let mut config = worker_config();
        config.database.url = Some("postgres://127.0.0.1:1/unused".to_owned().into());
        config.database.lock_connections = 18;
        let shard = &shards(&config, ExpectedIdentity::Unchecked)[0];
        let err = singleton_lock(&config, shard, 16)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("database.lock_connections = 18"), "{err}");
        assert!(err.contains("plus 4 (departed purge"), "{err}");
        assert!(err.contains("at least 20"), "{err}");
        singleton_lock(&config, shard, 14).unwrap();
    }

    /// In the shard form each shard's lock pool is its own `lock_connections`, checked per
    /// shard (the connection budget is shards x (`max_connections` + `lock_connections`)).
    #[tokio::test]
    async fn each_shards_lock_pool_is_sized_by_its_own_setting() {
        use crate::config::ShardConfig;
        let mut config = worker_config();
        config.database.url = None;
        for (id, size) in [("s0", 5), ("s1", 40)] {
            let shard = ShardConfig {
                url: Some(format!("postgres://127.0.0.1:1/{id}").into()),
                lock_connections: size,
                ..ShardConfig::default()
            };
            config.database.shards.insert(id.into(), shard);
        }
        let expected = ExpectedIdentity::Claimed(Some(uuid::Uuid::from_u128(7)));
        let [s0, s1] = <[ServedShard; 2]>::try_from(shards(&config, expected)).unwrap();
        let err = singleton_lock(&config, &s0, 2).err().unwrap().to_string();
        assert!(
            err.contains("database.shards.s0.lock_connections = 5"),
            "{err}"
        );
        singleton_lock(&config, &s0, 1).unwrap();
        let (_, pool) = singleton_lock(&config, &s1, 4).unwrap();
        // The lock pool checks the shard's identity like its request pool (T13).
        assert_eq!(pool.shard().as_str(), "s1");
        assert_eq!(pool.expected_identity(), expected.of(s1.id()).as_ref());
        assert!(pool.expected_identity().is_some());
    }

    /// Phase 8 (W2-RESIDENCY): the residency sweep (`postgres/tests/residency_sweep.rs`) runs
    /// every singleton and claims every kind against a tenant this shard does not hold (or
    /// holds fenced). A singleton or kind registered without being listed there fails here, so
    /// none escapes the sweep. Registration depends on two settings only (a `ReBAC` graph adds
    /// the outbox relay, Arweave its reconcile and real handlers); every combination is built,
    /// and their union must be the list.
    #[tokio::test]
    async fn every_singleton_and_kind_is_in_the_residency_sweep() {
        use std::collections::BTreeSet;

        let swept = include_str!("../../../../adapters/postgres/tests/residency_sweep.txt");
        let listed = |what: &str| -> BTreeSet<String> {
            swept
                .lines()
                .filter_map(|line| line.strip_prefix(what))
                .map(|name| name.trim().to_owned())
                .collect()
        };
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (mut singletons, mut kinds) = (BTreeSet::new(), BTreeSet::new());
        for (rebac, arweave) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut config = if arweave {
                crate::wiring::publishing::direct_worker_config(Some(dir.path()))
            } else {
                worker_config()
            };
            if rebac {
                config.authz = rebac_worker_config().authz;
            }
            let registry = registry(&config, &db, &CatalogDb::within(&db)).unwrap();
            singletons.extend(registry.singletons().iter().map(|t| t.name().to_owned()));
            kinds.extend(registry.limits().into_iter().map(|l| l.kind));
        }
        assert_eq!(singletons, listed("singleton "), "singletons");
        assert_eq!(kinds, listed("kind "), "job kinds");
    }

    /// A worker with the Pyloros backend; nothing connects to it while registering.
    fn rebac_worker_config() -> Config {
        use crate::config::AuthzBackend;
        let mut config = worker_config();
        config.authz.backend = AuthzBackend::Pyloros;
        config.authz.pyloros.url = Some("http://127.0.0.1:9".into());
        config.authz.pyloros.client_id = Some("rustdrive".into());
        config.authz.pyloros.client_secret = Some("test".to_owned().into());
        config
    }

    #[test]
    fn worker_ids_name_the_process() {
        let id = worker_id();
        assert!(id.contains(&format!(":{}:", std::process::id())), "{id}");
    }

    #[test]
    fn configured_kind_limits_override_the_registered_ones() {
        use crate::config::JobKindConfig;
        use rustdrive_application::jobs::testing::RecordingHandler;

        let mut config = Config::default();
        config.jobs.max_attempts = 9;
        config.jobs.kinds.insert(
            "b".into(),
            JobKindConfig {
                max_running: Some(4),
                max_attempts: Some(2),
            },
        );
        let mut registry = JobRegistry::with_max_attempts(config.jobs.max_attempts).unwrap();
        for kind in ["a", "b"] {
            registry
                .register(Arc::new(RecordingHandler::new(kind)), 1)
                .unwrap();
        }
        apply_overrides(&mut registry, &config.jobs).unwrap();
        let limits: Vec<_> = registry
            .limits()
            .into_iter()
            .map(|l| (l.kind, l.max_running, l.max_attempts))
            .collect();
        assert_eq!(limits, [("a".into(), 1, 9), ("b".into(), 4, 2)]);
    }

    #[tokio::test]
    async fn the_key_rotation_job_is_registered() {
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let registry = registry(&worker_config(), &db, &CatalogDb::within(&db)).unwrap();
        assert!(registry.handler("keys.rotate").is_some());
    }

    #[tokio::test]
    async fn the_virus_scan_job_is_registered() {
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let registry = registry(&worker_config(), &db, &CatalogDb::within(&db)).unwrap();
        assert!(registry.handler("virus_scan").is_some());
        let limit = registry
            .limits()
            .into_iter()
            .find(|l| l.kind == "virus_scan")
            .unwrap();
        assert_eq!(
            limit.max_running,
            super::super::virus_scan::MAX_RUNNING_SCANS
        );
    }

    #[test]
    fn a_configured_kind_without_a_handler_is_rejected() {
        let mut config = Config::default();
        config
            .jobs
            .kinds
            .insert("typo".into(), crate::config::JobKindConfig::default());
        let err = apply_overrides(&mut JobRegistry::new(), &config.jobs).unwrap_err();
        assert!(err.to_string().contains("jobs.kinds.typo"), "{err}");
    }

    #[tokio::test]
    async fn the_trash_purge_and_quarantine_sweep_are_registered_singletons() {
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://localhost/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let registry = registry(&worker_config(), &db, &CatalogDb::within(&db)).unwrap();
        let names: Vec<&str> = registry.singletons().iter().map(|t| t.name()).collect();
        assert!(names.contains(&TrashPurge::NAME), "{names:?}");
        assert!(names.contains(&QuarantineSweep::NAME), "{names:?}");
    }

    /// Every job that deletes for good on its own got the switch, with the configured pause
    /// (retention R17, R18): one built without it would ignore `retention.paused`.
    #[tokio::test]
    async fn the_deleting_singletons_share_the_configured_switch() {
        use rustdrive_application::content::gc::{BlobGc, BlobReconcile};
        use rustdrive_application::usecases::versions::VersionPrune;

        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://localhost/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let mut config = worker_config();
        config.retention.paused = true;
        let registry = registry(&config, &db, &CatalogDb::within(&db)).unwrap();
        for name in [
            TrashPurge::NAME,
            VersionPrune::NAME,
            BlobGc::NAME,
            BlobReconcile::NAME,
        ] {
            let mut tasks = registry.singletons().iter();
            let task = format!("{:?}", tasks.find(|t| t.name() == name).unwrap());
            assert!(task.contains("automatic: Some("), "{name}");
            assert!(task.contains("paused: true"), "{name}");
        }
    }

    #[tokio::test]
    async fn the_backfill_is_registered_and_the_relay_needs_a_graph() {
        use rustdrive_application::outbox::{OutboxRelay, RebacBackfill};
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://localhost/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let registry = registry(&worker_config(), &db, &CatalogDb::within(&db)).unwrap();
        let names: Vec<&str> = registry.singletons().iter().map(|t| t.name()).collect();
        assert!(names.contains(&RebacBackfill::NAME), "{names:?}");
        assert!(!names.contains(&OutboxRelay::NAME), "{names:?}");
    }

    #[test]
    fn loop_settings_come_from_the_jobs_section() {
        let mut config = Config::default();
        config.jobs.concurrency = 7;
        config.jobs.poll_interval_ms = 250;
        let settings = loop_settings(&config);
        assert_eq!(settings.concurrency, 7);
        assert_eq!(settings.poll_interval, Duration::from_millis(250));
    }
}
