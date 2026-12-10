//! The one router point (phase 8, decision T4): the only code that maps a tenant to a shard.
//!
//! Every PostgreSQL-backed port is built once per shard ([`ShardServices`]). After a request is
//! authenticated, [`TenantRouter::services`] looks the tenant's placement up and hands the use
//! case a [`TenantServices`]: that shard's services, with a unit of work bound to the tenant, so
//! each `begin()` of the use case enters the shard's tenant gate (T5). Use cases do not change;
//! interfaces hold the router instead of a `Services`, so a path that skips routing does not
//! compile.
//!
//! A router with one shard and no directory (single-database installations until the catalog
//! is wired, and every test built on fakes) sends every tenant to that shard at epoch 1.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{PlacementEpoch, RoutingKeyKind, ShardId};

use crate::error::AppError;
use crate::ports::tenant_directory::TenantDirectory;
use crate::tenancy::RoutingKeys;
use crate::uow::UnitOfWork;
use crate::usecases::{Services, Settings};

/// Binds a shard's transactions to one tenant (T5). The Postgres adapter
/// (`PgUnitOfWork::for_tenant`) enters the shard's tenant gate right after `BEGIN`: the shard
/// refuses a tenant it does not own (`tenant_not_here`) and fences one that is moving
/// (`tenant_moving` on the first write).
pub trait TenantBinding: Send + Sync + fmt::Debug {
    fn bind(&self, tenant: TenantId, epoch: PlacementEpoch) -> Arc<dyn UnitOfWork>;
}

/// The binding of a shard whose transactions are not gated: the shard's own unit of work for
/// every tenant. Fakes use it; so does a shard before its gate is wired.
#[derive(Debug, Clone)]
pub struct Unbound(pub Arc<dyn UnitOfWork>);

impl TenantBinding for Unbound {
    fn bind(&self, _tenant: TenantId, _epoch: PlacementEpoch) -> Arc<dyn UnitOfWork> {
        self.0.clone()
    }
}

/// One shard's ports: every PostgreSQL-backed port built over that shard's database.
#[derive(Debug, Clone)]
pub struct ShardServices {
    id: ShardId,
    services: Arc<Services>,
    binding: Arc<dyn TenantBinding>,
}

impl ShardServices {
    pub fn new(id: ShardId, services: Services, binding: Arc<dyn TenantBinding>) -> Self {
        Self {
            id,
            services: Arc::new(services),
            binding,
        }
    }

    /// A shard whose transactions are not bound to a tenant ([`Unbound`]).
    pub fn unbound(id: ShardId, services: Services) -> Self {
        let binding = Arc::new(Unbound(services.uow.clone()));
        Self::new(id, services, binding)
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

    /// The shard's services for `tenant`: every transaction of the unit of work runs for it.
    ///
    /// Only `uow` is rebound. Ports the wiring built over the shard's unit of work keep the
    /// unbound one (`authz`'s decision reads, `relationships`' outbox writes), so W2-GATE must
    /// rebind them too, or build them per binding, before the gate is enforced.
    pub fn for_tenant(&self, tenant: TenantId, epoch: PlacementEpoch) -> TenantServices {
        let mut services = Services::clone(&self.services);
        services.uow = self.binding.bind(tenant, epoch);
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
    /// The shard the services run on. Never shown to clients (T20).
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
    shards: BTreeMap<ShardId, ShardServices>,
    /// `None`: one shard, which holds every tenant.
    directory: Option<Arc<dyn TenantDirectory>>,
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
            shards: BTreeMap::from([(shard.id().clone(), shard)]),
            directory: None,
        }
    }

    /// `shards` (at least one), with `directory` saying which holds each tenant. Their use
    /// cases reserve routing keys in `directory` (T7).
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
            shards,
            directory: Some(directory),
        }
    }

    /// The services of `tenant`'s shard, bound to it. 503 `shard_unavailable` when the tenant
    /// has no placement or its shard is not served by this process; a directory error (the
    /// catalog down with nothing cached) is passed on.
    pub async fn services(&self, tenant: TenantId) -> Result<TenantServices, AppError> {
        let Some(directory) = &self.directory else {
            return Ok(self.sole()?.for_tenant(tenant, PlacementEpoch::FIRST));
        };
        let placement = directory
            .placement(tenant)
            .await?
            .ok_or_else(AppError::shard_unavailable)?;
        let shard = self
            .shards
            .get(&placement.shard)
            .ok_or_else(AppError::shard_unavailable)?;
        Ok(shard.for_tenant(tenant, placement.epoch))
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
            return Ok(Some(self.sole()?.for_key()));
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
}
