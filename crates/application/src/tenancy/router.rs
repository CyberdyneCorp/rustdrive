//! The one router point (phase 8, decision T4): the only code that maps a tenant to a shard.
//!
//! Every PostgreSQL-backed port is built once per shard ([`ShardServices`]). After a request is
//! authenticated, [`TenantRouter::services`] looks the tenant's placement up and hands the use
//! case a [`TenantServices`]: that shard's services, with a unit of work bound to the tenant, so
//! each `begin()` of the use case enters the shard's tenant gate (T5). Use cases do not change;
//! interfaces hold the router instead of a `Services`, so a path that skips routing does not
//! compile.
//!
//! With a catalog, the tenant's unit of work is routed ([`RoutedUow`]):
//!
//! - **Retry once** (T5): a shard that refuses the tenant (`tenant_not_here`: the cached
//!   placement is stale) ran nothing, so the router drops the cached placement, reads the
//!   catalog again and begins once more on the shard it names, counting
//!   `rustdrive_routing_retries_total`. Later transactions of the request go there directly.
//! - **Fail fast** (T23): after [`FAILURES_TO_OPEN`] consecutive connection failures a shard
//!   answers `shard_unavailable` at once for [`OPEN_FOR`], so requests do not pile up on a
//!   database that is down; then one transaction probes it while the others keep failing fast.
//!
//! A router with one shard and no directory (single-database installations until the catalog
//! is wired, and every test built on fakes) sends every tenant to that shard at epoch 1: there
//! is no other shard to retry on or to keep serving.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{PlacementEpoch, RoutingKeyKind, ShardId};
use tokio::time::Instant;

use super::consistency;
use crate::error::{AppError, ErrorCode};
use crate::ports::tenant_directory::TenantDirectory;
use crate::tenancy::{DirectoryCache, RoutingKeys};
use crate::uow::{ReadConsistency, ReadTx, Tx, UnitOfWork};
use crate::usecases::{Services, Settings};

/// Transactions a shard refused as `tenant_not_here` and the router retried (T6, T22).
pub const ROUTING_RETRIES: &str = "rustdrive_routing_retries_total";
/// Placement lookups of the routing cache, by `result`: `hit`, `miss`, `stale` (T6, T22).
pub const ROUTING_CACHE_REQUESTS: &str = "rustdrive_routing_cache_requests_total";

/// Consecutive connection failures after which a shard fails fast (T23).
pub const FAILURES_TO_OPEN: u32 = 3;
/// How long a shard fails fast before it is probed again (T23).
pub const OPEN_FOR: Duration = Duration::from_secs(5);

/// HELP texts of the routing metrics.
pub(crate) fn describe_metrics() {
    metrics::describe_counter!(
        ROUTING_RETRIES,
        "Transactions a shard refused as tenant_not_here and the router retried after \
         re-reading the placement"
    );
    metrics::describe_counter!(
        ROUTING_CACHE_REQUESTS,
        "Placement lookups of the routing cache, by result"
    );
}

/// Binds a shard's transactions to one tenant (T5). The Postgres adapter
/// (`PgUnitOfWork::for_tenant`) enters the shard's tenant gate right after `BEGIN`: the shard
/// refuses a tenant it does not own (`tenant_not_here`) and fences one that is moving
/// (`tenant_moving` on the first write).
pub trait TenantBinding: Send + Sync + fmt::Debug {
    fn bind(&self, tenant: TenantId, epoch: PlacementEpoch) -> Arc<dyn UnitOfWork>;
}

/// The binding of a shard whose transactions are not gated: the shard's own unit of work for
/// every tenant. Fakes use it.
#[derive(Debug, Clone)]
pub struct Unbound(pub Arc<dyn UnitOfWork>);

impl TenantBinding for Unbound {
    fn bind(&self, _tenant: TenantId, _epoch: PlacementEpoch) -> Arc<dyn UnitOfWork> {
        self.0.clone()
    }
}

/// Rebuilds, over a tenant's unit of work, the ports the wiring built over the shard's own:
/// the authorization port's reads (memberships, nodes, drives), the search index and the
/// relationship writes' outbox claims, so they pass the tenant gate (and follow a retry) like
/// the use case's own transactions.
pub trait TenantPorts: Send + Sync + fmt::Debug {
    /// `services.uow` is already the tenant's; rebuild what reads or writes through it.
    fn rebind(&self, services: &mut Services);
}

/// One shard's ports: every PostgreSQL-backed port built over that shard's database.
#[derive(Debug, Clone)]
pub struct ShardServices {
    id: ShardId,
    services: Arc<Services>,
    binding: Arc<dyn TenantBinding>,
    ports: Option<Arc<dyn TenantPorts>>,
    breaker: Arc<Breaker>,
}

impl ShardServices {
    pub fn new(id: ShardId, services: Services, binding: Arc<dyn TenantBinding>) -> Self {
        Self {
            id,
            services: Arc::new(services),
            binding,
            ports: None,
            breaker: Arc::default(),
        }
    }

    /// A shard whose transactions are not bound to a tenant ([`Unbound`]).
    pub fn unbound(id: ShardId, services: Services) -> Self {
        let binding = Arc::new(Unbound(services.uow.clone()));
        Self::new(id, services, binding)
    }

    /// Rebuilds `ports` over each tenant's unit of work ([`TenantPorts`]).
    #[must_use]
    pub fn with_ports(mut self, ports: Arc<dyn TenantPorts>) -> Self {
        self.ports = Some(ports);
        self
    }

    pub fn id(&self) -> &ShardId {
        &self.id
    }

    /// The shard's services, not bound to a tenant: for shard-bound work (worker runtimes, the
    /// shard's cross-tenant singletons), which filters by residency itself (T5), and for the
    /// wiring (provisioning, credential lookups). Requests get [`TenantServices`] from the
    /// router instead; interfaces never call this.
    pub fn shard_wide(&self) -> &Arc<Services> {
        &self.services
    }

    /// The shard's services for `tenant`: every transaction of the unit of work runs for it,
    /// and so do the ports [`TenantPorts`] rebuilds.
    pub fn for_tenant(&self, tenant: TenantId, epoch: PlacementEpoch) -> TenantServices {
        self.over(self.binding.bind(tenant, epoch), tenant)
    }

    /// The shard's services with `uow` as the tenant's unit of work.
    fn over(&self, uow: Arc<dyn UnitOfWork>, tenant: TenantId) -> TenantServices {
        let mut services = Services::clone(&self.services);
        services.uow = uow;
        if let Some(ports) = &self.ports {
            ports.rebind(&mut services);
        }
        TenantServices {
            shard: self.id.clone(),
            tenant: Some(tenant),
            services: Arc::new(services),
        }
    }

    /// The shard with its use cases reserving routing keys in `routes` (T7).
    fn with_routes(mut self, routes: RoutingKeys) -> Self {
        let mut services = Services::clone(&self.services);
        services.routes = routes;
        self.services = Arc::new(services);
        self
    }

    /// The shard's services for a lookup by a tenant-less key: the shard re-checks the key.
    fn for_key(&self) -> TenantServices {
        TenantServices {
            shard: self.id.clone(),
            tenant: None,
            services: self.services.clone(),
        }
    }
}

/// The services of the shard that holds a request's tenant. Dereferences to [`Services`], so a
/// use case takes `&tenant_services` where it took `&services`.
#[derive(Debug, Clone)]
pub struct TenantServices {
    shard: ShardId,
    tenant: Option<TenantId>,
    services: Arc<Services>,
}

impl TenantServices {
    /// The shard the services run on (where the request began). Never shown to clients (T20).
    pub fn shard(&self) -> &ShardId {
        &self.shard
    }

    /// The tenant the unit of work is bound to; `None` for a lookup by a tenant-less key
    /// ([`TenantRouter::route`]) on a single-shard router, whose shard re-checks the key.
    pub fn tenant(&self) -> Option<TenantId> {
        self.tenant
    }

    /// The services as a shared handle, for work that outlives the request (change streams).
    pub fn shared(&self) -> Arc<Services> {
        self.services.clone()
    }
}

impl Deref for TenantServices {
    type Target = Services;

    fn deref(&self) -> &Services {
        &self.services
    }
}

/// Hands each tenant the services of its shard.
#[derive(Debug, Clone)]
pub struct TenantRouter {
    shards: Arc<BTreeMap<ShardId, ShardServices>>,
    /// `None`: one shard, which holds every tenant.
    directory: Option<Arc<dyn TenantDirectory>>,
    /// The placement cache in front of `directory`, dropped for a tenant a shard refused.
    cache: Option<DirectoryCache>,
}

impl TenantRouter {
    /// One unbound shard `s0` holding every tenant: tests on fakes, and the interfaces' own
    /// tests, keep their single `Services`.
    pub fn single(services: Services) -> Self {
        Self::with_shard(ShardServices::unbound(ShardId::single(), services))
    }

    /// One shard holding every tenant, without a catalog (single-database mode).
    pub fn with_shard(shard: ShardServices) -> Self {
        Self {
            shards: Arc::new(BTreeMap::from([(shard.id().clone(), shard)])),
            directory: None,
            cache: None,
        }
    }

    /// `shards` (at least one), with `directory` saying which holds each tenant. Their use
    /// cases reserve routing keys in `directory` (T7). A retry reads `directory` again; when it
    /// is a cache, prefer [`TenantRouter::cached`], which drops the stale entry first.
    ///
    /// # Panics
    ///
    /// When `shards` is empty: a node serves at least one shard.
    pub fn new(
        shards: impl IntoIterator<Item = ShardServices>,
        directory: Arc<dyn TenantDirectory>,
    ) -> Self {
        let routes = RoutingKeys::catalog(directory.clone());
        let shards: BTreeMap<_, _> = shards
            .into_iter()
            .map(|s| (s.id().clone(), s.with_routes(routes.clone())))
            .collect();
        assert!(!shards.is_empty(), "a router needs at least one shard");
        Self {
            shards: Arc::new(shards),
            directory: Some(directory),
            cache: None,
        }
    }

    /// `shards` routed through the placement cache `cache` (T6).
    ///
    /// # Panics
    ///
    /// When `shards` is empty.
    pub fn cached(shards: impl IntoIterator<Item = ShardServices>, cache: DirectoryCache) -> Self {
        let mut router = Self::new(shards, Arc::new(cache.clone()));
        router.cache = Some(cache);
        router
    }

    /// The services of `tenant`'s shard, bound to it. 503 `shard_unavailable` when the tenant
    /// has no placement, its shard is not served by this process or fails fast (T23); a
    /// directory error (the catalog down with nothing cached) is passed on. The request's
    /// consistency token is checked against the placement epoch
    /// ([`consistency::note_placement`]).
    pub async fn services(&self, tenant: TenantId) -> Result<TenantServices, AppError> {
        if self.directory.is_none() {
            let sole = self.sole()?;
            consistency::note_placement(sole.id(), PlacementEpoch::FIRST);
            return Ok(sole.for_tenant(tenant, PlacementEpoch::FIRST));
        }
        let bound = self.locate(tenant).await?;
        let shard = bound.shard.clone();
        let uow = Arc::new(RoutedUow {
            router: self.clone(),
            tenant,
            bound: Mutex::new(bound),
        });
        Ok(shard.over(uow, tenant))
    }

    /// The services that answer a tenant-less key (a share-link or file-request token hash, an
    /// access key ID, a site slug): those of the key's tenant, or `None` when the catalog does
    /// not know the key (the caller answers as for an unknown key). A single-shard router
    /// answers with its shard, which re-checks the key.
    pub async fn route(
        &self,
        kind: RoutingKeyKind,
        key: &str,
    ) -> Result<Option<TenantServices>, AppError> {
        let Some(directory) = &self.directory else {
            let sole = self.sole()?;
            consistency::note_placement(sole.id(), PlacementEpoch::FIRST);
            return Ok(Some(sole.for_key()));
        };
        match directory.route(kind, key).await? {
            Some(tenant) => self.services(tenant).await.map(Some),
            None => Ok(None),
        }
    }

    /// The services of any shard, bound to no tenant: for the answer to a key the catalog does
    /// not know, which reads no tenant's rows but still counts against the installation-wide
    /// rate limits an unknown key costs (T7).
    pub fn keyless(&self) -> TenantServices {
        let any = self.shards.values().next();
        any.expect("a router has at least one shard").for_key()
    }

    /// The use-case settings, the same on every shard: for answers that need no tenant (the
    /// tus capabilities).
    pub fn settings(&self) -> &Settings {
        let any = self.shards.values().next();
        &any.expect("a router has at least one shard")
            .services
            .settings
    }

    /// The shard `id`, when this process serves it.
    pub fn shard(&self, id: &ShardId) -> Option<&ShardServices> {
        self.shards.get(id)
    }

    /// Every shard this process serves, by ID.
    pub fn shards(&self) -> impl Iterator<Item = &ShardServices> {
        self.shards.values()
    }

    /// The only shard of a router without a directory.
    fn sole(&self) -> Result<&ShardServices, AppError> {
        match self.shards.values().next() {
            Some(shard) if self.shards.len() == 1 => Ok(shard),
            _ => Err(AppError::shard_unavailable()),
        }
    }

    /// `tenant`'s shard by its placement, and the shard's unit of work bound to it. Notes the
    /// placement for the request's consistency token.
    async fn locate(&self, tenant: TenantId) -> Result<Bound, AppError> {
        let directory = self
            .directory
            .as_ref()
            .ok_or_else(AppError::shard_unavailable)?;
        let placement = directory
            .placement(tenant)
            .await?
            .ok_or_else(AppError::shard_unavailable)?;
        let shard = self
            .shards
            .get(&placement.shard)
            .ok_or_else(AppError::shard_unavailable)?;
        shard.breaker.check()?;
        // A retry that re-reads the placement notes the new one.
        consistency::note_placement(shard.id(), placement.epoch);
        Ok(Bound {
            uow: shard.binding.bind(tenant, placement.epoch),
            shard: shard.clone(),
        })
    }

    /// [`TenantRouter::locate`] after dropping the cached placement a shard refused.
    async fn relocate(&self, tenant: TenantId) -> Result<Bound, AppError> {
        if let Some(cache) = &self.cache {
            cache.invalidate(tenant);
        }
        self.locate(tenant).await
    }
}

/// A shard and its unit of work for one tenant.
#[derive(Debug, Clone)]
struct Bound {
    shard: ShardServices,
    uow: Arc<dyn UnitOfWork>,
}

impl Bound {
    /// Opens a transaction through `open`, unless the shard fails fast, and counts a
    /// connection failure against the shard. Such a failure is `shard_unavailable`, so the
    /// shard's tenants see the same answer whether the shard just failed or fails fast.
    async fn open<T, F, Fut>(&self, open: &F) -> Result<T, AppError>
    where
        F: Fn(Arc<dyn UnitOfWork>) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        self.shard.breaker.admit()?;
        let opened = open(self.uow.clone()).await;
        let failed = opened.as_ref().err().is_some_and(is_connection_failure);
        self.shard.breaker.record(failed);
        opened.map_err(|err| {
            if failed {
                AppError::shard_unavailable().with_source(err)
            } else {
                err
            }
        })
    }
}

/// An error of `begin` that says the database could not be used: unreachable, its pool
/// exhausted, or another shard's database.
fn is_connection_failure(err: &AppError) -> bool {
    matches!(
        err.code(),
        ErrorCode::Unavailable | ErrorCode::ShardUnavailable
    )
}

/// A tenant's unit of work on a sharded router: the transactions of its shard, re-routed once
/// when the shard refuses the tenant.
#[derive(Debug)]
struct RoutedUow {
    router: TenantRouter,
    tenant: TenantId,
    /// Where the request's transactions go; moved by a successful retry.
    bound: Mutex<Bound>,
}

impl RoutedUow {
    fn bound(&self) -> Bound {
        self.bound
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn open<T, F, Fut>(&self, open: F) -> Result<T, AppError>
    where
        F: Fn(Arc<dyn UnitOfWork>) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        match self.bound().open(&open).await {
            Err(err) if err.code() == ErrorCode::TenantNotHere => self.retry(&open).await,
            opened => opened,
        }
    }

    /// The shard refused the tenant before anything ran: read the placement again and begin
    /// once more where it points.
    async fn retry<T, F, Fut>(&self, open: &F) -> Result<T, AppError>
    where
        F: Fn(Arc<dyn UnitOfWork>) -> Fut,
        Fut: Future<Output = Result<T, AppError>>,
    {
        metrics::counter!(ROUTING_RETRIES).increment(1);
        let fresh = self.router.relocate(self.tenant).await?;
        let opened = fresh.open(open).await?;
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner) = fresh;
        Ok(opened)
    }
}

#[async_trait::async_trait]
impl UnitOfWork for RoutedUow {
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
        self.open(|uow| async move { uow.begin().await }).await
    }

    async fn begin_read(&self, consistency: ReadConsistency) -> Result<Box<dyn ReadTx>, AppError> {
        self.open(|uow| async move { uow.begin_read(consistency).await })
            .await
    }
}

/// A shard's fail-fast state (T23): consecutive connection failures, and until when the shard
/// answers `shard_unavailable` without being tried.
#[derive(Debug, Default)]
struct Breaker {
    state: Mutex<BreakerState>,
}

#[derive(Debug, Default)]
struct BreakerState {
    failures: u32,
    open_until: Option<Instant>,
}

impl Breaker {
    fn state(&self) -> std::sync::MutexGuard<'_, BreakerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `shard_unavailable` while the shard fails fast; claims nothing (routing a request).
    fn check(&self) -> Result<(), AppError> {
        match self.state().open_until {
            Some(until) if Instant::now() < until => Err(AppError::shard_unavailable()),
            _ => Ok(()),
        }
    }

    /// Admits a transaction: `shard_unavailable` while the shard fails fast. Once the window
    /// has passed, the first transaction admitted is the probe: the window starts again for
    /// the others until the probe's result is recorded, so a down shard is tried by one
    /// transaction, not by every waiting one. A probe that never records (cancelled) frees the
    /// next window's probe.
    fn admit(&self) -> Result<(), AppError> {
        let mut state = self.state();
        let now = Instant::now();
        match state.open_until {
            Some(until) if now < until => Err(AppError::shard_unavailable()),
            Some(_) => {
                state.open_until = Some(now + OPEN_FOR);
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Counts an attempt. Any answer of the database closes the breaker; a failure past the
    /// threshold opens it again, so a probe that fails fails fast for another window.
    fn record(&self, failed: bool) {
        let mut state = self.state();
        if !failed {
            *state = BreakerState::default();
            return;
        }
        state.failures = state.failures.saturating_add(1);
        if state.failures >= FAILURES_TO_OPEN {
            state.open_until = Some(Instant::now() + OPEN_FOR);
        }
    }
}

#[cfg(test)]
mod breaker_tests {
    use super::*;

    fn opened() -> Breaker {
        let breaker = Breaker::default();
        for _ in 0..FAILURES_TO_OPEN {
            breaker.admit().unwrap();
            breaker.record(true);
        }
        breaker
    }

    /// After the window one transaction probes the shard; the others keep failing fast until
    /// its result is recorded.
    #[tokio::test(start_paused = true)]
    async fn after_the_window_one_probe_is_admitted_and_the_others_fail_fast() {
        let breaker = opened();
        assert!(breaker.check().is_err() && breaker.admit().is_err());
        tokio::time::advance(OPEN_FOR).await;
        assert!(breaker.check().is_ok(), "the window is over");
        breaker.admit().expect("the probe");
        assert!(breaker.admit().is_err(), "a second transaction fails fast");
        assert!(breaker.check().is_err(), "so does routing");
        breaker.record(false);
        breaker.admit().unwrap();
        breaker.admit().unwrap();
    }

    /// A probe that never reports back (its request was cancelled) does not hold the shard
    /// shut: the next window admits another one.
    #[tokio::test(start_paused = true)]
    async fn a_probe_that_never_reports_frees_the_next_windows_probe() {
        let breaker = opened();
        tokio::time::advance(OPEN_FOR).await;
        breaker.admit().expect("the probe");
        tokio::time::advance(OPEN_FOR).await;
        breaker.admit().expect("the next probe");
        assert!(breaker.admit().is_err());
    }
}
