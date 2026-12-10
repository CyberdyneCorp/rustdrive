//! Per-shard readiness (phase 8, decision T13).
//!
//! - [`ShardHealth`]: what a node knows about one shard: whether its last conclusive readiness
//!   check passed.
//! - [`ShardProbe`]: the readiness probe of one shard (`shard:<id>`, or `database` on a node
//!   that serves a single shard). It checks the shard on a connection of its own, outside the
//!   request pool, so a saturated pool never reads as a shard that is down. A pool opened with
//!   [`Database::connect_shard_lazy`] has its identity checked there too: a database that is
//!   another shard's (or claimed none) fails the probe naming both identities, and one that
//!   is the configured shard again clears the mismatch the pool recorded. Only a conclusive
//!   answer changes [`ShardHealth`] and `rustdrive_shard_ready{shard}`: the schema is current,
//!   the schema is behind, the identity does not match, or the database refused or failed the
//!   check. A check that the
//!   readiness timeout cuts off, or that the server turns away for lack of connection slots
//!   (53300), fails the probe but leaves the shard's state as it was, so load never makes a
//!   shard refuse its tenants.
//! - [`AnyShardProbe`]: `shards`, which gates readiness: it fails only when no shard is usable.
//!   A single shard that is down or behind the schema does not take the node out of rotation;
//!   only its tenants get `shard_unavailable`. It shares each shard probe's answer, so a round
//!   checks each shard once.
//! - [`CatalogProbe`]: `catalog`, gating, with `rustdrive_catalog_ready`.
//! - [`GuardedBinding`]: wraps a shard's tenant binding, so a routed transaction on a shard whose
//!   last conclusive check failed fails at once with 503 `shard_unavailable` (`Retry-After`),
//!   and a connection failure reaches the client as `shard_unavailable` too. The fail-fast
//!   window after repeated connection failures (T23) is the tenant router's (W2-GATE).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::future::select_ok;
use rustdrive_application::tenancy::TenantBinding;
use rustdrive_application::uow::{ReadConsistency, ReadTx, Tx, UnitOfWork};
use rustdrive_application::{AppError, ErrorCode, HealthProbe, ProbeError};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{PlacementEpoch, ShardId};
use sqlx::{Connection, PgConnection};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::catalog::CatalogDb;
use crate::error::redact;
use crate::{Database, MIGRATOR};

/// `rustdrive_shard_ready{shard}`: 1 while the shard is reachable and at the binary's schema.
pub const SHARD_READY: &str = "rustdrive_shard_ready";
/// `rustdrive_catalog_ready`: 1 while the catalog is reachable and at the catalog schema.
pub const CATALOG_READY: &str = "rustdrive_catalog_ready";
/// How long a shard's check answers every probe that asks for it (`shards` and `shard:<id>` of
/// one readiness round).
const SHARED_FOR: Duration = Duration::from_secs(1);
/// Postgres' `too_many_connections`: the server is full, which says nothing about the shard.
const TOO_MANY_CONNECTIONS: &str = "53300";

/// What this node knows about one shard's availability. Shared by its probe and its guarded
/// transactions.
#[derive(Debug)]
pub struct ShardHealth {
    shard: ShardId,
    /// The last conclusive readiness check passed (`true` until the first one ran).
    ready: AtomicBool,
}

impl ShardHealth {
    pub fn new(shard: ShardId) -> Arc<Self> {
        Arc::new(Self {
            shard,
            ready: AtomicBool::new(true),
        })
    }

    pub fn shard(&self) -> &ShardId {
        &self.shard
    }

    /// Whether routed transactions may run: the last conclusive check passed.
    pub fn is_usable(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// Records a conclusive readiness check, in `rustdrive_shard_ready{shard}` too.
    pub fn record_check(&self, ready: bool) {
        self.ready.store(ready, Ordering::Release);
        let shard = self.shard.as_str().to_owned();
        metrics::gauge!(SHARD_READY, "shard" => shard).set(if ready { 1.0 } else { 0.0 });
    }
}

/// What one check of a shard found.
#[derive(Debug)]
enum Finding {
    Current,
    Behind(Vec<i64>),
    /// The database refused the connection or failed the check.
    Failed(String),
    /// The server was full: nothing is known about the shard.
    Inconclusive(String),
}

impl Finding {
    /// The readiness the finding proves, if any.
    fn ready(&self) -> Option<bool> {
        match self {
            Self::Current => Some(true),
            Self::Behind(_) | Self::Failed(_) => Some(false),
            Self::Inconclusive(_) => None,
        }
    }

    fn outcome(self) -> Result<(), ProbeError> {
        match self {
            Self::Current => Ok(()),
            Self::Behind(pending) => Err(ProbeError(format!(
                "schema behind: pending migrations {pending:?}; run `rustdrive migrate`"
            ))),
            Self::Failed(err) | Self::Inconclusive(err) => Err(ProbeError(err)),
        }
    }
}

/// Checks `db`'s identity (when its pool checks one) and schema on a connection of its own,
/// which is closed again.
async fn check(db: &Database) -> Finding {
    let options = db.pool().connect_options();
    let mut conn = match PgConnection::connect_with(&options).await {
        Ok(conn) => conn,
        Err(err) => return connect_failed(&err),
    };
    let finding = inspect(db, &mut conn).await;
    // Best effort: the server ends the session when the socket closes anyway.
    let _ = conn.close().await;
    finding
}

/// The identity first (T13): a database that is not the configured shard is refused whatever
/// its schema, with a finding that names the expected and the found identity. A matching
/// identity clears a mismatch the pool recorded, so the shard serves again.
async fn inspect(db: &Database, conn: &mut PgConnection) -> Finding {
    if let Some(identity) = db.identity_check() {
        match identity.verify(conn).await {
            Ok(Ok(())) => {}
            Ok(Err(mismatch)) => return Finding::Failed(mismatch),
            Err(err) => return Finding::Failed(redact(&err)),
        }
    }
    match applied_migrations(conn).await {
        Ok(applied) => {
            let pending: Vec<i64> = MIGRATOR
                .iter()
                .map(|m| m.version)
                .filter(|v| !applied.contains(v))
                .collect();
            if pending.is_empty() {
                Finding::Current
            } else {
                Finding::Behind(pending)
            }
        }
        Err(err) => Finding::Failed(redact(&err)),
    }
}

fn connect_failed(err: &sqlx::Error) -> Finding {
    let full = matches!(
        err,
        sqlx::Error::Database(db) if db.code().as_deref() == Some(TOO_MANY_CONNECTIONS)
    );
    if full {
        Finding::Inconclusive(format!("cannot check the shard: {}", redact(err)))
    } else {
        Finding::Failed(format!("cannot reach the shard: {}", redact(err)))
    }
}

async fn applied_migrations(conn: &mut PgConnection) -> Result<BTreeSet<i64>, sqlx::Error> {
    let table: Option<String> = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations')::text")
        .fetch_one(&mut *conn)
        .await?;
    if table.is_none() {
        return Ok(BTreeSet::new());
    }
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
            .fetch_all(&mut *conn)
            .await?;
    Ok(applied.into_iter().collect())
}

/// When a shard was last checked, and what the check answered.
type LastCheck = (Instant, Result<(), String>);

/// The readiness probe of one shard: reachable and at this binary's schema. Clones share the
/// last answer, for [`SHARED_FOR`].
#[derive(Debug, Clone)]
pub struct ShardProbe {
    name: &'static str,
    db: Database,
    health: Arc<ShardHealth>,
    gates: bool,
    last: Arc<Mutex<Option<LastCheck>>>,
}

impl ShardProbe {
    /// The probe of the only shard a node serves: `database`, gating readiness as it always
    /// did.
    pub fn sole(db: Database, health: Arc<ShardHealth>) -> Self {
        Self::named("database", db, health, true)
    }

    /// The probe of one of several shards: `shard:<id>`, reported but not gating (the
    /// [`AnyShardProbe`] gates).
    pub fn one_of_many(db: Database, health: Arc<ShardHealth>) -> Self {
        // One name per configured shard, made once at startup: the leak is bounded.
        let name: &'static str = Box::leak(format!("shard:{}", health.shard()).into_boxed_str());
        Self::named(name, db, health, false)
    }

    fn named(name: &'static str, db: Database, health: Arc<ShardHealth>, gates: bool) -> Self {
        Self {
            name,
            db,
            health,
            gates,
            last: Arc::new(Mutex::new(None)),
        }
    }

    pub fn health(&self) -> &Arc<ShardHealth> {
        &self.health
    }

    /// Checks the shard, or answers with a check made less than [`SHARED_FOR`] ago, and records
    /// a conclusive finding. A check dropped before it answers (the readiness timeout ran out)
    /// records nothing.
    async fn probe(&self) -> Result<(), ProbeError> {
        let mut last = self.last.lock().await;
        if let Some((at, outcome)) = &*last
            && at.elapsed() < SHARED_FOR
        {
            return outcome.clone().map_err(ProbeError);
        }
        let finding = check(&self.db).await;
        if let Some(ready) = finding.ready() {
            self.health.record_check(ready);
        }
        let outcome = finding.outcome();
        let shared = outcome.as_ref().copied().map_err(|e| e.0.clone());
        *last = Some((Instant::now(), shared));
        outcome
    }
}

#[async_trait]
impl HealthProbe for ShardProbe {
    fn name(&self) -> &'static str {
        self.name
    }

    async fn check(&self) -> Result<(), ProbeError> {
        self.probe().await
    }

    fn gates_readiness(&self) -> bool {
        self.gates
    }
}

/// `shards`: usable while at least one shard is.
#[derive(Debug, Clone)]
pub struct AnyShardProbe {
    shards: Vec<ShardProbe>,
}

impl AnyShardProbe {
    /// `shards` are the per-shard probes the node also reports: they share their checks.
    pub fn new(shards: Vec<ShardProbe>) -> Self {
        Self { shards }
    }
}

#[async_trait]
impl HealthProbe for AnyShardProbe {
    fn name(&self) -> &'static str {
        "shards"
    }

    /// Passes as soon as one shard does: a shard that does not answer never holds the node's
    /// readiness back while another is usable.
    async fn check(&self) -> Result<(), ProbeError> {
        if self.shards.is_empty() {
            return Err(ProbeError("no shard is configured".into()));
        }
        let checks = self.shards.iter().map(|shard| Box::pin(shard.probe()));
        match select_ok(checks).await {
            Ok(_) => Ok(()),
            Err(_) => Err(ProbeError("no shard is usable".into())),
        }
    }
}

/// `catalog`: the catalog answers and is at this binary's catalog schema.
#[derive(Debug, Clone)]
pub struct CatalogProbe(pub CatalogDb);

#[async_trait]
impl HealthProbe for CatalogProbe {
    fn name(&self) -> &'static str {
        "catalog"
    }

    async fn check(&self) -> Result<(), ProbeError> {
        let outcome = self.0.check().await;
        metrics::gauge!(CATALOG_READY).set(if outcome.is_ok() { 1.0 } else { 0.0 });
        outcome
    }
}

/// A shard's tenant binding whose transactions fail fast while the shard is not usable.
#[derive(Debug)]
pub struct GuardedBinding {
    inner: Arc<dyn TenantBinding>,
    health: Arc<ShardHealth>,
}

impl GuardedBinding {
    pub fn new(inner: Arc<dyn TenantBinding>, health: Arc<ShardHealth>) -> Self {
        Self { inner, health }
    }
}

impl TenantBinding for GuardedBinding {
    fn bind(&self, tenant: TenantId, epoch: PlacementEpoch) -> Arc<dyn UnitOfWork> {
        Arc::new(GuardedUnitOfWork {
            inner: self.inner.bind(tenant, epoch),
            health: self.health.clone(),
        })
    }
}

/// A unit of work that refuses to begin on a shard that is not usable.
#[derive(Debug)]
pub struct GuardedUnitOfWork {
    inner: Arc<dyn UnitOfWork>,
    health: Arc<ShardHealth>,
}

impl GuardedUnitOfWork {
    pub fn new(inner: Arc<dyn UnitOfWork>, health: Arc<ShardHealth>) -> Self {
        Self { inner, health }
    }

    fn admit(&self) -> Result<(), AppError> {
        if self.health.is_usable() {
            Ok(())
        } else {
            Err(AppError::shard_unavailable())
        }
    }
}

/// A connection failure is the shard's: `shard_unavailable`.
fn settle<T>(began: Result<T, AppError>) -> Result<T, AppError> {
    match began {
        Err(err) if err.code() == ErrorCode::Unavailable => Err(AppError::shard_unavailable()),
        other => other,
    }
}

#[async_trait]
impl UnitOfWork for GuardedUnitOfWork {
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
        self.admit()?;
        settle(self.inner.begin().await)
    }

    async fn begin_read(&self, consistency: ReadConsistency) -> Result<Box<dyn ReadTx>, AppError> {
        self.admit()?;
        settle(self.inner.begin_read(consistency).await)
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::fakes::FakeWorld;
    use rustdrive_application::tenancy::Unbound;

    use super::*;

    #[derive(Debug)]
    struct Down;

    #[async_trait]
    impl UnitOfWork for Down {
        async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
            Err(AppError::unavailable("the database is unavailable"))
        }
    }

    fn guarded(inner: Arc<dyn UnitOfWork>) -> (Arc<dyn UnitOfWork>, Arc<ShardHealth>) {
        let health = ShardHealth::new(ShardId::parse("s1").unwrap());
        let binding = GuardedBinding::new(Arc::new(Unbound(inner)), health.clone());
        let uow = binding.bind(
            TenantId::from_uuid(uuid::Uuid::from_u128(1)),
            PlacementEpoch::FIRST,
        );
        (uow, health)
    }

    fn lazy_db(url: &str) -> Database {
        Database::connect_lazy(&crate::DbSettings {
            url: url.into(),
            max_connections: 1,
        })
        .unwrap()
    }

    #[tokio::test]
    async fn a_shard_that_failed_its_check_refuses_routed_transactions() {
        let world = FakeWorld::new();
        let (uow, health) = guarded(world.uow.clone());
        assert!(uow.begin().await.is_ok());
        health.record_check(false);
        let err = uow.begin().await.err().unwrap();
        assert_eq!(err.code(), ErrorCode::ShardUnavailable);
        assert!(err.retry_after().is_some());
        health.record_check(true);
        assert!(uow.begin().await.is_ok());
    }

    /// Connection failures answer `shard_unavailable` but do not close the shard: the fail-fast
    /// window is the router's (W2-GATE).
    #[tokio::test]
    async fn a_connection_failure_is_shard_unavailable() {
        let (uow, health) = guarded(Arc::new(Down));
        for _ in 0..5 {
            let err = uow.begin().await.err().unwrap();
            assert_eq!(
                err.code(),
                ErrorCode::ShardUnavailable,
                "never `unavailable`"
            );
        }
        assert!(health.is_usable());
    }

    #[tokio::test]
    async fn other_errors_pass_through() {
        #[derive(Debug)]
        struct Broken;
        #[async_trait]
        impl UnitOfWork for Broken {
            async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
                Err(AppError::internal("boom"))
            }
        }
        let (uow, health) = guarded(Arc::new(Broken));
        let err = uow.begin().await.err().unwrap();
        assert_eq!(err.code(), ErrorCode::Internal);
        assert!(health.is_usable());
    }

    #[tokio::test]
    async fn the_ready_gauge_follows_each_check() {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        let health = ShardHealth::new(ShardId::parse("s7").unwrap());
        health.record_check(false);
        assert!(
            handle
                .render()
                .contains("rustdrive_shard_ready{shard=\"s7\"} 0")
        );
        health.record_check(true);
        assert!(
            handle
                .render()
                .contains("rustdrive_shard_ready{shard=\"s7\"} 1")
        );
    }

    /// A refused connection is conclusive: the shard is down.
    #[tokio::test]
    async fn probes_are_named_after_their_shard_unless_it_is_the_only_one() {
        let db = lazy_db("postgres://u:p@127.0.0.1:1/none");
        let health = ShardHealth::new(ShardId::parse("s1").unwrap());
        let sole = ShardProbe::sole(db.clone(), health.clone());
        assert_eq!((sole.name(), sole.gates_readiness()), ("database", true));
        let many = ShardProbe::one_of_many(db, health.clone());
        assert_eq!((many.name(), many.gates_readiness()), ("shard:s1", false));
        let any = AnyShardProbe::new(vec![many]);
        assert!(any.gates_readiness());
        assert!(any.check().await.is_err(), "nothing answers on port 1");
        assert!(!health.is_usable(), "the refused connection is recorded");
    }

    /// The readiness timeout cutting off a check that has not answered (a server that accepts
    /// the connection but is too busy to answer) changes nothing: the shard's tenants keep
    /// being served.
    #[tokio::test]
    async fn a_check_cut_off_by_the_readiness_timeout_leaves_the_shard_usable() {
        // Accepts TCP connections (the backlog) and never answers the startup message.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("postgres://u:p@{}/none", silent.local_addr().unwrap());
        let health = ShardHealth::new(ShardId::parse("s1").unwrap());
        let probe = ShardProbe::one_of_many(lazy_db(&url), health.clone());
        let cut = tokio::time::timeout(Duration::from_millis(200), probe.check()).await;
        assert!(cut.is_err(), "still waiting for the server");
        assert!(health.is_usable());
        let world = FakeWorld::new();
        let uow = GuardedUnitOfWork::new(world.uow.clone(), health);
        assert!(uow.begin().await.is_ok(), "transactions are not refused");
        drop(silent);
    }

    /// `shards` and `shard:<id>` of one round share one check per shard.
    #[tokio::test]
    async fn probes_of_one_round_share_the_shards_check() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = silent.local_addr().unwrap();
        drop(silent);
        // Nothing listens there now: each check that runs is refused, and is recorded.
        let url = format!("postgres://u:p@{addr}/none");
        let health = ShardHealth::new(ShardId::parse("s1").unwrap());
        let probe = ShardProbe::one_of_many(lazy_db(&url), health.clone());
        let any = AnyShardProbe::new(vec![probe.clone()]);
        assert!(any.check().await.is_err());
        assert!(!health.is_usable());
        // Within the round, the shard's own probe answers from the shared check.
        health.record_check(true);
        assert!(probe.check().await.is_err());
        assert!(health.is_usable(), "not checked again");
    }
}
