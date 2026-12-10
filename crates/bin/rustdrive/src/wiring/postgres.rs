//! The shard databases, the catalog and the transactional repositories (phase 8, decisions
//! T11, T13, T14; `docs/ops/sharding/runtime.md`).
//!
//! A node opens every configured shard ([`NodeShards`]): one lazy pool per shard with its own
//! replica, and its readiness. A node with more than one shard also opens the catalog, which
//! routes tenants to shards. `rustdrive migrate` migrates the catalog and every shard
//! ([`migrate_all`]).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anyhow::{anyhow, bail};
use rustdrive_application::ports::SearchIndex;
use rustdrive_application::{HealthProbe, UnitOfWork};
use rustdrive_domain::shard::ShardId;
use rustdrive_postgres::catalog::CatalogDb;
use rustdrive_postgres::shard_probe::{AnyShardProbe, CatalogProbe, ShardHealth, ShardProbe};
use rustdrive_postgres::{Database, DbSettings, PgSearchIndex, PgUnitOfWork};
use secrecy::ExposeSecret;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::config::{Config, ShardConnection};

/// Shards migrated at once by `rustdrive migrate`.
const PARALLEL_MIGRATIONS: usize = 4;

/// A shard this node serves: its settings, its pools and what the node knows of its health.
#[derive(Debug, Clone)]
pub struct ServedShard {
    pub conn: ShardConnection,
    pub db: Database,
    pub health: Arc<ShardHealth>,
}

impl ServedShard {
    pub fn id(&self) -> &ShardId {
        &self.conn.id
    }
}

/// Every configured shard, by ID, and the catalog: the process's one catalog pool, which
/// routes tenants on a node with more than one shard and holds the installation-wide state
/// (rate limits, IPFS heartbeats; T3) on every node.
#[derive(Debug, Clone)]
pub struct NodeShards {
    shards: Vec<ServedShard>,
    catalog: CatalogDb,
}

impl NodeShards {
    /// Lazy pools for every shard (each with its replica) and the catalog. Nothing connects
    /// yet: readiness reports what is unreachable.
    pub fn open(config: &Config) -> anyhow::Result<Self> {
        let shards = config
            .database
            .shard_connections()?
            .into_values()
            .map(open_shard)
            .collect::<anyhow::Result<Vec<_>>>()?;
        if shards.is_empty() {
            bail!("database.url is not set");
        }
        let catalog = catalog(config)?;
        Ok(Self { shards, catalog })
    }

    pub fn shards(&self) -> &[ServedShard] {
        &self.shards
    }

    /// The first shard by ID: the only one of a single-shard node.
    pub fn first(&self) -> &ServedShard {
        &self.shards[0]
    }

    /// The catalog, on a node that routes through it (more than one shard). A single shard
    /// holds every tenant and needs no catalog to route.
    pub fn catalog(&self) -> Option<&CatalogDb> {
        (self.shards.len() > 1).then_some(&self.catalog)
    }

    /// The process's catalog pool, on every node: the rate limits and the IPFS heartbeats
    /// live there (T3), so it is shared by every shard's services and the worker.
    pub fn catalog_db(&self) -> &CatalogDb {
        &self.catalog
    }

    /// The shards whose jobs and singletons this node's worker runs: `worker.shards`, or every
    /// shard when it is empty.
    pub fn for_worker(&self, config: &Config) -> Vec<&ServedShard> {
        let names = &config.worker.shards;
        self.shards
            .iter()
            .filter(|s| names.is_empty() || names.iter().any(|n| n == s.id().as_str()))
            .collect()
    }

    /// The readiness probes of the databases: `database` on a single-shard node; otherwise
    /// `catalog` and `shards` (both gating) and one `shard:<id>` per shard (reported only), so
    /// one shard down or behind keeps the node ready while its tenants get
    /// `shard_unavailable`.
    pub fn probes(&self) -> Vec<Arc<dyn HealthProbe>> {
        let Some(catalog) = self.catalog() else {
            let sole = self.first();
            return vec![Arc::new(ShardProbe::sole(
                sole.db.clone(),
                sole.health.clone(),
            ))];
        };
        let each: Vec<ShardProbe> = self
            .shards
            .iter()
            .map(|s| ShardProbe::one_of_many(s.db.clone(), s.health.clone()))
            .collect();
        let mut probes: Vec<Arc<dyn HealthProbe>> = vec![
            Arc::new(CatalogProbe(catalog.clone())),
            Arc::new(AnyShardProbe::new(each.clone())),
        ];
        probes.extend(
            each.into_iter()
                .map(|p| Arc::new(p) as Arc<dyn HealthProbe>),
        );
        probes
    }

    /// Refuses to start when every shard is behind the binary's schema, unless told to migrate.
    /// A shard that is behind while others are current only warns: it stays unavailable (its
    /// tenants get `shard_unavailable`) until it is migrated. An unreachable shard does not
    /// stop startup: readiness reports it and re-checks its schema once it is back.
    pub async fn check_schema(
        &self,
        config: &Config,
        migrate_on_start: bool,
    ) -> anyhow::Result<()> {
        if migrate_on_start {
            let outcomes = migrate_all(config).await;
            log_outcomes(&outcomes);
            return ensure_migrated(&outcomes);
        }
        let mut behind = Vec::new();
        for shard in &self.shards {
            match shard.db.status().await {
                Ok(status) if !status.is_current() => {
                    // Refused from the first request, not only after the first readiness check.
                    shard.health.record_check(false);
                    behind.push((shard.id(), status.pending));
                }
                Ok(_) => shard.health.record_check(true),
                Err(err) => warn_unreachable(shard.id(), &err),
            }
        }
        if !behind.is_empty() && behind.len() == self.shards.len() {
            let pending: Vec<_> = behind.into_iter().flat_map(|(_, p)| p).collect();
            bail!(
                "database schema is behind this binary (pending migrations {pending:?}); run \
                 `rustdrive migrate`"
            );
        }
        for (shard, pending) in behind {
            warn_behind(shard, &pending);
        }
        Ok(())
    }

    /// Reports the primary pools in `rustdrive_db_pool_connections{pool="primary"}`, one series
    /// per shard.
    pub fn export_pool_metrics(&self) {
        export_pool_metrics(
            self.shards.iter().map(|s| s.db.clone()).collect(),
            "primary",
        );
    }
}

#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 0"
)]
fn warn_unreachable(shard: &ShardId, err: &rustdrive_postgres::DbError) {
    tracing::warn!(%shard, error = %err, "shard unreachable at startup; schema not checked yet");
}

#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 0"
)]
fn warn_behind(shard: &ShardId, pending: &[i64]) {
    tracing::warn!(
        %shard,
        ?pending,
        "shard schema is behind this binary; its tenants are unavailable until `rustdrive migrate`"
    );
}

fn open_shard(conn: ShardConnection) -> anyhow::Result<ServedShard> {
    let db = Database::connect_lazy(&DbSettings {
        url: conn.url.expose_secret().to_owned(),
        max_connections: conn.max_connections,
    })?
    .labelled(conn.id.clone());
    let db = super::replica::attach(db, &conn)?;
    let health = ShardHealth::new(conn.id.clone());
    Ok(ServedShard { conn, db, health })
}

/// The first shard's pool (`database.*`, or the first `database.shards.<id>.*` in the shard
/// form) with its replica: the admin commands that are not per shard yet.
pub fn database(config: &Config) -> anyhow::Result<Database> {
    let shard = config
        .database
        .served_shard()
        .ok_or_else(|| anyhow!("database.url is not set"))?;
    Ok(open_shard(shard)?.db)
}

/// The catalog's pool: `database.catalog.url`, else shard `s0`'s database (the first shard's
/// when there is no `s0`), where the catalog lives in schema `rustdrive_catalog`.
pub fn catalog(config: &Config) -> anyhow::Result<CatalogDb> {
    let size = config.database.catalog_connection().max_connections;
    catalog_sized(config, size)
}

/// A pool of `max_connections` on the catalog's database, as [`catalog`] finds it: the
/// worker's catalog lock pool.
pub fn catalog_sized(config: &Config, max_connections: u32) -> anyhow::Result<CatalogDb> {
    let catalog = config.database.catalog_connection();
    let url = if let Some(url) = catalog.url {
        url
    } else {
        let shards = config.database.shard_connections()?;
        let home = shards
            .get(&ShardId::single())
            .or_else(|| shards.values().next())
            .ok_or_else(|| anyhow!("database.url is not set"))?;
        home.url.clone()
    };
    Ok(CatalogDb::connect_lazy(&DbSettings {
        url: url.expose_secret().to_owned(),
        max_connections,
    })?)
}

/// What one database's migration run did.
#[derive(Debug)]
pub struct MigrationOutcome {
    /// `catalog` or `shard <id>`.
    pub target: String,
    /// The versions applied, or why it failed.
    pub result: Result<Vec<i64>, String>,
}

impl MigrationOutcome {
    /// One line of `rustdrive migrate`'s report.
    pub fn line(&self) -> String {
        match &self.result {
            Ok(applied) if applied.is_empty() => {
                format!("{}: schema is current; nothing applied", self.target)
            }
            Ok(applied) => format!("{}: applied {applied:?}", self.target),
            Err(err) => format!("{}: failed: {err}", self.target),
        }
    }
}

/// Migrates the catalog, then every shard (up to [`PARALLEL_MIGRATIONS`] at once, each under
/// sqlx's own advisory lock), and reports each database in that order. Running it again
/// applies nothing. A failure of one database does not stop the others.
pub async fn migrate_all(config: &Config) -> Vec<MigrationOutcome> {
    let mut outcomes = vec![MigrationOutcome {
        target: "catalog".into(),
        result: migrate_catalog(config).await,
    }];
    match config.database.shard_connections() {
        Ok(shards) => outcomes.extend(migrate_shards(shards.into_values().collect()).await),
        Err(err) => outcomes.push(MigrationOutcome {
            target: "shards".into(),
            result: Err(err.to_string()),
        }),
    }
    outcomes
}

async fn migrate_catalog(config: &Config) -> Result<Vec<i64>, String> {
    let catalog = catalog(config).map_err(|e| format!("{e:#}"))?;
    catalog.migrate().await.map_err(|e| e.to_string())
}

async fn migrate_shards(shards: Vec<ShardConnection>) -> Vec<MigrationOutcome> {
    let permits = Arc::new(Semaphore::new(PARALLEL_MIGRATIONS));
    let runs = shards.into_iter().map(|conn| {
        let permits = permits.clone();
        let id = conn.id.clone();
        let run = async move {
            let _permit = permits.acquire_owned().await;
            migrate_shard(&conn).await
        };
        (id, run)
    });
    join_by_shard(runs).await
}

/// Runs each shard's migration on a task of its own and reports every shard in ID order. A
/// task that panicked or was cancelled is that shard's failure, never a missing line.
async fn join_by_shard<F>(runs: impl IntoIterator<Item = (ShardId, F)>) -> Vec<MigrationOutcome>
where
    F: Future<Output = Result<Vec<i64>, String>> + Send + 'static,
{
    let mut tasks = JoinSet::new();
    let mut shards = HashMap::new();
    for (shard, run) in runs {
        shards.insert(tasks.spawn(run).id(), shard);
    }
    let mut done = BTreeMap::new();
    while let Some(joined) = tasks.join_next_with_id().await {
        let (task, result) = match joined {
            Ok((task, result)) => (task, result),
            Err(err) => (err.id(), Err(format!("the migration task failed: {err}"))),
        };
        if let Some(shard) = shards.remove(&task) {
            let target = format!("shard {shard}");
            done.insert(shard, MigrationOutcome { target, result });
        }
    }
    done.into_values().collect()
}

async fn migrate_shard(conn: &ShardConnection) -> Result<Vec<i64>, String> {
    let db = Database::connect_lazy(&DbSettings {
        url: conn.url.expose_secret().to_owned(),
        // sqlx migrates on one connection; the second checks the schema.
        max_connections: 2,
    })
    .map_err(|e| e.to_string())?;
    db.migrate().await.map_err(|e| e.to_string())
}

/// Logs each database's outcome, with the report line (`schema is current; nothing applied`).
#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 2"
)]
pub fn log_outcomes(outcomes: &[MigrationOutcome]) {
    for outcome in outcomes {
        match &outcome.result {
            Ok(applied) => {
                tracing::info!(target_db = %outcome.target, ?applied, "{}", outcome.line());
            }
            Err(err) => {
                tracing::error!(target_db = %outcome.target, error = %err, "migration failed");
            }
        }
    }
}

/// Fails naming every database whose migration failed.
pub fn ensure_migrated(outcomes: &[MigrationOutcome]) -> anyhow::Result<()> {
    let failed: Vec<&str> = outcomes
        .iter()
        .filter(|o| o.result.is_err())
        .map(|o| o.target.as_str())
        .collect();
    if failed.is_empty() {
        Ok(())
    } else {
        bail!("migration failed for {}", failed.join(", "))
    }
}

/// Transactions that wake event-bus subscribers after committing events.
pub fn unit_of_work(db: &Database) -> Arc<dyn UnitOfWork> {
    Arc::new(PgUnitOfWork::new(db).with_bus(super::event_bus::event_bus(db)))
}

/// Search candidates over `nodes` (design D-3.4), outside any transaction.
pub fn search_index(db: &Database) -> Arc<dyn SearchIndex> {
    Arc::new(PgSearchIndex::new(db))
}

/// Reports `pools` as `pool` in `rustdrive_db_pool_connections` at every metrics scrape, one
/// series per shard (its `shard` label, T22).
pub fn export_pool_metrics(pools: Vec<Database>, pool: &'static str) {
    rustdrive_http::metrics::on_scrape(move || {
        for db in &pools {
            db.record_pool_metrics(pool);
        }
        Box::pin(std::future::ready(()))
    });
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;

    use super::*;
    use crate::config::ShardConfig;

    fn shard(url: &str) -> ShardConfig {
        ShardConfig {
            url: Some(SecretString::from(url)),
            ..ShardConfig::default()
        }
    }

    fn two_shards() -> Config {
        let mut config = Config::default();
        let shards = &mut config.database.shards;
        shards.insert("s0".into(), shard("postgres://u:p@127.0.0.1:1/zero"));
        shards.insert("s1".into(), shard("postgres://u:p@127.0.0.1:1/one"));
        config
    }

    fn names(probes: &[Arc<dyn HealthProbe>]) -> Vec<(&'static str, bool)> {
        probes
            .iter()
            .map(|p| (p.name(), p.gates_readiness()))
            .collect()
    }

    #[tokio::test]
    async fn a_single_database_is_one_shard_probed_as_database() {
        let mut config = Config::default();
        config.database.url = Some(SecretString::from("postgres://u:p@127.0.0.1:1/db"));
        let shards = NodeShards::open(&config).unwrap();
        assert_eq!(shards.shards().len(), 1);
        assert_eq!(shards.first().id().as_str(), "s0");
        assert!(
            shards.catalog().is_none(),
            "one shard routes without the catalog"
        );
        assert_eq!(names(&shards.probes()), [("database", true)]);
    }

    #[tokio::test]
    async fn two_shards_are_probed_each_and_gated_by_catalog_and_any_shard() {
        let shards = NodeShards::open(&two_shards()).unwrap();
        let ids: Vec<&str> = shards.shards().iter().map(|s| s.id().as_str()).collect();
        assert_eq!(ids, ["s0", "s1"]);
        assert!(shards.catalog().is_some());
        assert_eq!(
            names(&shards.probes()),
            [
                ("catalog", true),
                ("shards", true),
                ("shard:s0", false),
                ("shard:s1", false)
            ]
        );
    }

    #[tokio::test]
    async fn a_worker_runs_the_shards_it_is_given_or_all() {
        let mut config = two_shards();
        let shards = NodeShards::open(&config).unwrap();
        assert_eq!(shards.for_worker(&config).len(), 2);
        config.worker.shards = vec!["s1".into()];
        let served: Vec<&str> = shards
            .for_worker(&config)
            .iter()
            .map(|s| s.id().as_str())
            .collect();
        assert_eq!(served, ["s1"]);
    }

    #[tokio::test]
    async fn each_shard_gets_its_own_replica() {
        let mut config = two_shards();
        let s0 = config.database.shards.get_mut("s0").unwrap();
        s0.replica_url = Some(SecretString::from("postgres://r:p@127.0.0.1:1/zero"));
        let shards = NodeShards::open(&config).unwrap();
        assert!(shards.shards()[0].db.replica().is_some());
        assert!(shards.shards()[1].db.replica().is_none());
    }

    #[test]
    fn the_migration_report_names_each_database() {
        let outcomes = [
            MigrationOutcome {
                target: "catalog".into(),
                result: Ok(vec![1150, 1151]),
            },
            MigrationOutcome {
                target: "shard s0".into(),
                result: Ok(vec![]),
            },
            MigrationOutcome {
                target: "shard s1".into(),
                result: Err("cannot reach the database".into()),
            },
        ];
        let lines: Vec<String> = outcomes.iter().map(MigrationOutcome::line).collect();
        assert_eq!(
            lines,
            [
                "catalog: applied [1150, 1151]",
                "shard s0: schema is current; nothing applied",
                "shard s1: failed: cannot reach the database"
            ]
        );
        let err = ensure_migrated(&outcomes).unwrap_err().to_string();
        assert_eq!(err, "migration failed for shard s1");
        assert!(ensure_migrated(&outcomes[..2]).is_ok());
    }

    /// A shard whose migration task panicked is reported as failed, so `rustdrive migrate`
    /// exits non-zero (T13).
    #[tokio::test]
    async fn a_panicked_shard_migration_is_a_failure_not_a_missing_line() {
        type Run = std::pin::Pin<Box<dyn Future<Output = Result<Vec<i64>, String>> + Send>>;
        let ok: Run = Box::pin(async { Ok(vec![1100]) });
        let panics: Run = Box::pin(async { panic!("boom") });
        let id = |s: &str| ShardId::parse(s).unwrap();
        let outcomes = join_by_shard([(id("s1"), panics), (id("s0"), ok)]).await;
        let lines: Vec<String> = outcomes.iter().map(MigrationOutcome::line).collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0], "shard s0: applied [1100]");
        assert!(
            lines[1].starts_with("shard s1: failed: the migration task failed"),
            "{lines:?}"
        );
        let err = ensure_migrated(&outcomes).unwrap_err().to_string();
        assert_eq!(err, "migration failed for shard s1");
    }

    #[tokio::test]
    async fn the_catalog_lives_in_s0_unless_it_has_its_own_url() {
        let config = two_shards();
        assert!(catalog(&config).is_ok());
        let none = Config::default();
        assert!(catalog(&none).is_err(), "no database at all");
    }
}
