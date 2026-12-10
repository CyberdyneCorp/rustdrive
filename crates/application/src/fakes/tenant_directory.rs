//! An in-memory catalog: placements, routing keys and shards behind one mutex, so every call is
//! atomic like the catalog's transactions. Changes are announced on a broadcast channel, as
//! the catalog's `rustdrive_placements` notifications are.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementPolicy, PlacementState, RoutingKeyKind, Shard, ShardId,
    ShardState, least_tenants, short_id_for,
};
use rustdrive_domain::{OrgId, TenantId};
use tokio::sync::broadcast;

use crate::error::AppError;
use crate::ports::IdGen;
use crate::ports::tenant_directory::{
    PlacementChange, PlacementChanges, Reservation, TenantDirectory, check_route_key, route_taken,
};

/// Notifications queued per subscriber before it is told to resync.
const CAPACITY: usize = 256;

/// How many fresh tenant IDs `provision` tries before giving up on `short_id` collisions.
pub const PROVISION_ATTEMPTS: usize = 8;

#[derive(Debug, Default)]
struct Catalog {
    shards: BTreeMap<ShardId, Shard>,
    placements: HashMap<TenantId, Placement>,
    routes: HashMap<(RoutingKeyKind, String), TenantId>,
}

impl Catalog {
    fn by_org(&self, org: &OrgId) -> Option<&Placement> {
        self.placements.values().find(|p| &p.org == org)
    }

    fn short_id_taken(&self, short_id: &str) -> bool {
        self.placements.values().any(|p| p.short_id == short_id)
    }

    fn pick(&self, policy: &PlacementPolicy) -> Result<ShardId, AppError> {
        let picked = match policy {
            PlacementPolicy::Shard(id) => self
                .shards
                .get(id)
                .filter(|s| s.state == ShardState::Active)
                .map(|s| s.id.clone()),
            PlacementPolicy::LeastTenants => {
                let counted = self.shards.values().map(|s| (s, self.tenants_on(&s.id)));
                least_tenants(counted).cloned()
            }
        };
        picked.ok_or_else(|| AppError::unavailable("no shard accepts new tenants"))
    }

    fn tenants_on(&self, shard: &ShardId) -> u64 {
        let count = self
            .placements
            .values()
            .filter(|p| &p.shard == shard)
            .count();
        u64::try_from(count).unwrap_or(u64::MAX)
    }
}

/// The fake directory. `set_unavailable(true)` makes every call fail with 503, like a catalog
/// outage.
#[derive(Debug)]
pub struct FakeTenantDirectory {
    catalog: Mutex<Catalog>,
    ids: Arc<dyn IdGen>,
    changes: broadcast::Sender<PlacementChange>,
    unavailable: AtomicBool,
}

impl FakeTenantDirectory {
    pub fn new(ids: Arc<dyn IdGen>) -> Self {
        Self {
            catalog: Mutex::default(),
            ids,
            changes: broadcast::channel(CAPACITY).0,
            unavailable: AtomicBool::new(false),
        }
    }

    /// Registers (or replaces) a shard.
    pub fn add_shard(&self, shard: Shard) {
        self.lock().shards.insert(shard.id.clone(), shard);
    }

    /// Stores a placement as is (seeding, or a move's cut-over) and announces it.
    pub fn put_placement(&self, placement: Placement) {
        let tenant = placement.tenant;
        self.lock().placements.insert(tenant, placement);
        self.announce(PlacementChange::Tenant(tenant));
    }

    /// Asks every subscriber to resync, as a reconnect of the catalog listener does.
    pub fn announce_resync(&self) {
        self.announce(PlacementChange::Resync);
    }

    pub fn set_unavailable(&self, unavailable: bool) {
        self.unavailable.store(unavailable, Ordering::SeqCst);
    }

    fn announce(&self, change: PlacementChange) {
        // No subscriber is not an error.
        let _ = self.changes.send(change);
    }

    fn lock(&self) -> MutexGuard<'_, Catalog> {
        self.catalog.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The catalog, or 503 while it is "down".
    fn up(&self) -> Result<MutexGuard<'_, Catalog>, AppError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(AppError::unavailable("the catalog is unavailable"));
        }
        Ok(self.lock())
    }

    /// A tenant ID whose `short_id` no placement holds.
    fn fresh_tenant(&self, catalog: &Catalog) -> Result<TenantId, AppError> {
        (0..PROVISION_ATTEMPTS)
            .map(|_| TenantId::from_uuid(self.ids.next()))
            .find(|t| {
                !catalog.placements.contains_key(t) && !catalog.short_id_taken(&short_id_for(*t))
            })
            .ok_or_else(|| AppError::internal("no free short_id after several attempts"))
    }
}

#[async_trait]
impl TenantDirectory for FakeTenantDirectory {
    async fn placement(&self, tenant: TenantId) -> Result<Option<Placement>, AppError> {
        Ok(self.up()?.placements.get(&tenant).cloned())
    }

    async fn by_org(&self, org: &OrgId) -> Result<Option<Placement>, AppError> {
        Ok(self.up()?.by_org(org).cloned())
    }

    async fn route(&self, kind: RoutingKeyKind, key: &str) -> Result<Option<TenantId>, AppError> {
        Ok(self.up()?.routes.get(&(kind, key.to_owned())).copied())
    }

    async fn reserve_route(
        &self,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
    ) -> Result<Reservation, AppError> {
        check_route_key(kind, key)?;
        let mut catalog = self.up()?;
        let slot = (kind, key.to_owned());
        // The order of PgTenantDirectory: a held key answers with its holder before the
        // tenant's placement is looked at (the foreign key fires only on an insert).
        if let Some(holder) = catalog.routes.get(&slot) {
            return if *holder == tenant {
                Ok(Reservation::AlreadyHeld)
            } else {
                Err(route_taken(kind))
            };
        }
        if !catalog.placements.contains_key(&tenant) {
            return Err(AppError::invalid("the tenant has no placement"));
        }
        catalog.routes.insert(slot, tenant);
        Ok(Reservation::Fresh)
    }

    async fn release_route(
        &self,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
    ) -> Result<(), AppError> {
        let mut catalog = self.up()?;
        let slot = (kind, key.to_owned());
        if catalog.routes.get(&slot) == Some(&tenant) {
            catalog.routes.remove(&slot);
        }
        Ok(())
    }

    async fn provision(
        &self,
        org: &OrgId,
        policy: &PlacementPolicy,
    ) -> Result<Placement, AppError> {
        let mut catalog = self.up()?;
        if let Some(existing) = catalog.by_org(org) {
            return Ok(existing.clone());
        }
        let shard = catalog.pick(policy)?;
        let tenant = self.fresh_tenant(&catalog)?;
        let placement = Placement {
            tenant,
            org: org.clone(),
            short_id: short_id_for(tenant),
            shard,
            epoch: PlacementEpoch::FIRST,
            state: PlacementState::Provisioning,
        };
        catalog.placements.insert(tenant, placement.clone());
        drop(catalog);
        self.announce(PlacementChange::Tenant(tenant));
        Ok(placement)
    }

    async fn activate(&self, tenant: TenantId) -> Result<(), AppError> {
        let mut catalog = self.up()?;
        let Some(placement) = catalog.placements.get_mut(&tenant) else {
            return Ok(());
        };
        if placement.state != PlacementState::Provisioning {
            return Ok(());
        }
        placement.state = PlacementState::Active;
        drop(catalog);
        self.announce(PlacementChange::Tenant(tenant));
        Ok(())
    }

    async fn shards(&self) -> Result<Vec<Shard>, AppError> {
        Ok(self.up()?.shards.values().cloned().collect())
    }

    async fn subscribe(&self) -> Result<PlacementChanges, AppError> {
        let receiver = self.changes.subscribe();
        Ok(Box::pin(futures::stream::unfold(
            receiver,
            |mut receiver| async move {
                let change = match receiver.recv().await {
                    Ok(change) => change,
                    Err(broadcast::error::RecvError::Lagged(_)) => PlacementChange::Resync,
                    Err(broadcast::error::RecvError::Closed) => return None,
                };
                Some((change, receiver))
            },
        )))
    }
}
