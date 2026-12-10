//! The catalog database (phase 8, decisions T2, T3, T6–T8): `PgTenantDirectory` over the
//! catalog pool ([`CatalogDb`]).
//!
//! - [`admin`]: what the operator commands read and write (`rustdrive admin`).
//! - [`migrate`]: the pool, the catalog migration set and the `catalog` readiness probe.
//! - `placements`: placements by tenant and organization, provisioning and activation.
//! - `routing_keys`: the tenant-less keys of anonymous and credential entry points.
//! - `shards`: the shard registry.
//! - `listener`: `rustdrive_placements` notifications for the routing caches.
//! - `moves`: tenant moves in the catalog, and their statements on the shards (W2-MOVE-CORE).
//! - [`routes_reconcile`]: both sides of `catalog.routes_reconcile`.
//!
//! Queries are checked at run time, not by `sqlx::query!`: the catalog's tables live in their
//! own schema, which the offline query cache (built against a shard database) does not see.

pub mod admin;
mod listener;
pub mod migrate;
mod moves;
mod placements;
pub mod routes_reconcile;
mod routing_keys;
mod shards;

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::IdGen;
use rustdrive_application::ports::tenant_directory::{
    PlacementChanges, Reservation, TenantDirectory,
};
use rustdrive_domain::shard::{Placement, PlacementPolicy, RoutingKeyKind, Shard};
use rustdrive_domain::{OrgId, TenantId};
use sqlx::PgPool;

pub use listener::CHANNEL;
pub use migrate::{CATALOG_MIGRATOR, CATALOG_SCHEMA, CatalogDb};
pub use moves::{PgMoveStore, PgShardMoveControl};
pub use routes_reconcile::{PgCatalogRoutes, PgShardRoutes};

/// The [`TenantDirectory`] over the catalog database.
#[derive(Debug, Clone)]
pub struct PgTenantDirectory {
    pool: PgPool,
    ids: Arc<dyn IdGen>,
}

impl PgTenantDirectory {
    /// `ids` draws the tenant IDs of new placements (`UUIDv7` in production).
    pub fn new(catalog: &CatalogDb, ids: Arc<dyn IdGen>) -> Self {
        Self {
            pool: catalog.pool().clone(),
            ids,
        }
    }

    /// Registers `shard`, or updates its state, intake and weight (`rustdrive admin shard`).
    pub async fn register_shard(&self, shard: &Shard) -> Result<(), AppError> {
        shards::register(&self.pool, shard).await
    }
}

#[async_trait]
impl TenantDirectory for PgTenantDirectory {
    async fn placement(&self, tenant: TenantId) -> Result<Option<Placement>, AppError> {
        placements::by_tenant(&self.pool, tenant).await
    }

    async fn by_org(&self, org: &OrgId) -> Result<Option<Placement>, AppError> {
        placements::by_org(&self.pool, org).await
    }

    async fn route(&self, kind: RoutingKeyKind, key: &str) -> Result<Option<TenantId>, AppError> {
        routing_keys::route(&self.pool, kind, key).await
    }

    async fn reserve_route(
        &self,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
    ) -> Result<Reservation, AppError> {
        routing_keys::reserve(&self.pool, kind, key, tenant).await
    }

    async fn release_route(
        &self,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
    ) -> Result<(), AppError> {
        routing_keys::release(&self.pool, kind, key, tenant).await
    }

    async fn provision(
        &self,
        org: &OrgId,
        policy: &PlacementPolicy,
    ) -> Result<Placement, AppError> {
        placements::provision(&self.pool, self.ids.as_ref(), org, policy).await
    }

    async fn activate(&self, tenant: TenantId) -> Result<(), AppError> {
        placements::activate(&self.pool, tenant).await
    }

    async fn shards(&self) -> Result<Vec<Shard>, AppError> {
        shards::list(&self.pool).await
    }

    async fn subscribe(&self) -> Result<PlacementChanges, AppError> {
        listener::subscribe(&self.pool).await
    }
}
