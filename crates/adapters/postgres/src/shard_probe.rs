//! Per-shard readiness and failure isolation (phase 8, decisions T13 and T23).
//!
//! - [`ShardHealth`]: what a node knows about one shard: whether its last readiness check
//!   passed, and the fail-fast window. After [`FAIL_FAST_AFTER`] consecutive connection
//!   failures the shard fails fast for [`FAIL_FAST_FOR`], so request tasks do not pile up on the
//!   pool's 3 s acquire timeout; the next transaction after the window tries again.
//! - [`ShardProbe`]: the readiness probe of one shard (`shard:<id>`, or `database` on a node
//!   that serves a single shard). It records its outcome in [`ShardHealth`] and in
//!   `rustdrive_shard_ready{shard}`.
//! - [`AnyShardProbe`]: `shards`, which gates readiness: it fails only when no shard is usable.
//!   A single shard that is down or behind the schema does not take the node out of rotation;
//!   only its tenants get `shard_unavailable`.
//! - [`CatalogProbe`]: `catalog`, gating, with `rustdrive_catalog_ready`.
//! - [`GuardedBinding`]: wraps a shard's tenant binding, so a routed transaction on a shard that
//!   is not usable fails at once with 503 `shard_unavailable` (`Retry-After`), and a connection
//!   failure reaches the client as `shard_unavailable` too.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures::future::select_ok;
use rustdrive_application::tenancy::TenantBinding;
use rustdrive_application::uow::{ReadConsistency, ReadTx, Tx, UnitOfWork};
use rustdrive_application::{AppError, ErrorCode, HealthProbe, ProbeError};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{PlacementEpoch, ShardId};
use tokio::time::Instant;

use crate::Database;
use crate::catalog::CatalogDb;

/// `rustdrive_shard_ready{shard}`: 1 while the shard is reachable and at the binary's schema.
pub const SHARD_READY: &str = "rustdrive_shard_ready";
/// `rustdrive_catalog_ready`: 1 while the catalog is reachable and at the catalog schema.
pub const CATALOG_READY: &str = "rustdrive_catalog_ready";
/// Consecutive connection failures after which a shard fails fast.
pub const FAIL_FAST_AFTER: u32 = 3;
/// How long a shard fails fast before it is tried again.
pub const FAIL_FAST_FOR: Duration = Duration::from_secs(5);

/// What this node knows about one shard's availability. Shared by its probe and its guarded
/// transactions.
#[derive(Debug)]
pub struct ShardHealth {
    shard: ShardId,
    /// The last readiness check passed (`true` until the first one ran).
    ready: AtomicBool,
    /// Consecutive connection failures since the last success.
    failures: AtomicU32,
    /// While set and in the future, transactions fail fast.
    fail_fast_until: Mutex<Option<Instant>>,
}

impl ShardHealth {
    pub fn new(shard: ShardId) -> Arc<Self> {
        Arc::new(Self {
            shard,
            ready: AtomicBool::new(true),
            failures: AtomicU32::new(0),
            fail_fast_until: Mutex::new(None),
        })
    }

    pub fn shard(&self) -> &ShardId {
        &self.shard
    }

    /// Whether routed transactions may run: the last check passed and no fail-fast window is
    /// open.
    pub fn is_usable(&self) -> bool {
        self.ready.load(Ordering::Acquire) && !self.failing_fast()
    }

    /// Records a readiness check's outcome, in `rustdrive_shard_ready{shard}` too.
    pub fn record_check(&self, ready: bool) {
        self.ready.store(ready, Ordering::Release);
        if ready {
            self.connected();
        }
        let shard = self.shard.as_str().to_owned();
        metrics::gauge!(SHARD_READY, "shard" => shard).set(if ready { 1.0 } else { 0.0 });
    }

    /// A transaction reached the shard: the failure count starts over.
    pub fn connected(&self) {
        self.failures.store(0, Ordering::Release);
    }

    /// A transaction could not reach the shard. The [`FAIL_FAST_AFTER`]th in a row opens the
    /// fail-fast window.
    pub fn connection_failed(&self) {
        let failures = self.failures.fetch_add(1, Ordering::AcqRel) + 1;
        if failures >= FAIL_FAST_AFTER {
            self.failures.store(0, Ordering::Release);
            *self.window() = Some(Instant::now() + FAIL_FAST_FOR);
            tracing::warn!(shard = %self.shard, "shard unreachable; failing fast for 5 s");
        }
    }

    fn failing_fast(&self) -> bool {
        let mut window = self.window();
        match *window {
            Some(until) if Instant::now() < until => true,
            Some(_) => {
                *window = None;
                false
            }
            None => false,
        }
    }

    fn window(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.fail_fast_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// The readiness probe of one shard: reachable and at this binary's schema.
#[derive(Debug, Clone)]
pub struct ShardProbe {
    name: &'static str,
    db: Database,
    health: Arc<ShardHealth>,
    gates: bool,
}

impl ShardProbe {
    /// The probe of the only shard a node serves: `database`, gating readiness as it always
    /// did.
    pub fn sole(db: Database, health: Arc<ShardHealth>) -> Self {
        Self {
            name: "database",
            db,
            health,
            gates: true,
        }
    }

    /// The probe of one of several shards: `shard:<id>`, reported but not gating (the
    /// [`AnyShardProbe`] gates).
    pub fn one_of_many(db: Database, health: Arc<ShardHealth>) -> Self {
        // One name per configured shard, made once at startup: the leak is bounded.
        let name: &'static str = Box::leak(format!("shard:{}", health.shard()).into_boxed_str());
        Self {
            name,
            db,
            health,
            gates: false,
        }
    }

    pub fn health(&self) -> &Arc<ShardHealth> {
        &self.health
    }

    /// Checks the shard and records the outcome. A check dropped before it answers (the
    /// readiness timeout ran out) counts as failed.
    async fn probe(&self) -> Result<(), ProbeError> {
        let mut unanswered = Unanswered(Some(&self.health));
        let outcome = self.probe_quietly().await;
        unanswered.0 = None;
        outcome
    }

    /// Checks the shard and records the outcome, if it answers.
    async fn probe_quietly(&self) -> Result<(), ProbeError> {
        let status = self
            .db
            .status()
            .await
            .map_err(|e| ProbeError(e.to_string()));
        let outcome = match status {
            Ok(status) if status.is_current() => Ok(()),
            Ok(status) => Err(ProbeError(format!(
                "schema behind: pending migrations {:?}; run `rustdrive migrate`",
                status.pending
            ))),
            Err(err) => Err(err),
        };
        self.health.record_check(outcome.is_ok());
        outcome
    }
}

/// Marks a shard failed when its check is dropped before it answered.
struct Unanswered<'a>(Option<&'a ShardHealth>);

impl Drop for Unanswered<'_> {
    fn drop(&mut self) {
        if let Some(health) = self.0 {
            health.record_check(false);
        }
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
    pub fn new(shards: Vec<ShardProbe>) -> Self {
        Self { shards }
    }
}

#[async_trait]
impl HealthProbe for AnyShardProbe {
    fn name(&self) -> &'static str {
        "shards"
    }

    /// Passes as soon as one shard does: a shard that does not answer (its pool waits out
    /// its acquire timeout) never holds the node's readiness back while another is usable.
    async fn check(&self) -> Result<(), ProbeError> {
        if self.shards.is_empty() {
            return Err(ProbeError("no shard is configured".into()));
        }
        let checks = self
            .shards
            .iter()
            .map(|shard| Box::pin(shard.probe_quietly()));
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

    /// Counts a connection failure as the shard's and reports it as `shard_unavailable`.
    fn settle<T>(&self, began: Result<T, AppError>) -> Result<T, AppError> {
        match began {
            Ok(tx) => {
                self.health.connected();
                Ok(tx)
            }
            Err(err) if err.code() == ErrorCode::Unavailable => {
                self.health.connection_failed();
                Err(AppError::shard_unavailable())
            }
            Err(err) => Err(err),
        }
    }
}

#[async_trait]
impl UnitOfWork for GuardedUnitOfWork {
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
        self.admit()?;
        self.settle(self.inner.begin().await)
    }

    async fn begin_read(&self, consistency: ReadConsistency) -> Result<Box<dyn ReadTx>, AppError> {
        self.admit()?;
        self.settle(self.inner.begin_read(consistency).await)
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

    #[tokio::test(start_paused = true)]
    async fn three_connection_failures_open_a_five_second_fail_fast_window() {
        let (uow, health) = guarded(Arc::new(Down));
        for _ in 0..FAIL_FAST_AFTER {
            let err = uow.begin().await.err().unwrap();
            assert_eq!(
                err.code(),
                ErrorCode::ShardUnavailable,
                "never `unavailable`"
            );
            assert!(health.ready.load(Ordering::Acquire));
        }
        assert!(!health.is_usable(), "failing fast");
        tokio::time::advance(FAIL_FAST_FOR.saturating_sub(Duration::from_millis(1))).await;
        assert!(!health.is_usable());
        tokio::time::advance(Duration::from_millis(2)).await;
        assert!(health.is_usable(), "tried again after the window");
    }

    #[tokio::test]
    async fn other_errors_pass_through_and_do_not_count() {
        #[derive(Debug)]
        struct Broken;
        #[async_trait]
        impl UnitOfWork for Broken {
            async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
                Err(AppError::internal("boom"))
            }
        }
        let (uow, health) = guarded(Arc::new(Broken));
        for _ in 0..5 {
            let err = uow.begin().await.err().unwrap();
            assert_eq!(err.code(), ErrorCode::Internal);
        }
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

    #[tokio::test]
    async fn probes_are_named_after_their_shard_unless_it_is_the_only_one() {
        let db = Database::connect_lazy(&crate::DbSettings {
            url: "postgres://u:p@127.0.0.1:1/none".into(),
            max_connections: 1,
        })
        .unwrap();
        let health = ShardHealth::new(ShardId::parse("s1").unwrap());
        let sole = ShardProbe::sole(db.clone(), health.clone());
        assert_eq!((sole.name(), sole.gates_readiness()), ("database", true));
        let many = ShardProbe::one_of_many(db, health.clone());
        assert_eq!((many.name(), many.gates_readiness()), ("shard:s1", false));
        let any = AnyShardProbe::new(vec![many]);
        assert!(any.gates_readiness());
        assert!(any.check().await.is_err(), "nothing answers on port 1");
        assert!(!health.is_usable(), "the failed check is recorded");
    }

    /// The readiness timeout dropping a check that has not answered marks the shard failed,
    /// so its tenants fail fast instead of each waiting out the pool.
    #[tokio::test]
    async fn a_check_cut_off_by_the_readiness_timeout_counts_as_failed() {
        let db = Database::connect_lazy(&crate::DbSettings {
            url: "postgres://u:p@127.0.0.1:1/none".into(),
            max_connections: 1,
        })
        .unwrap();
        let health = ShardHealth::new(ShardId::parse("s1").unwrap());
        let probe = ShardProbe::one_of_many(db, health.clone());
        let cut = tokio::time::timeout(Duration::from_millis(1), probe.check()).await;
        assert!(cut.is_err(), "still waiting for the pool");
        assert!(!health.is_usable());
    }
}
