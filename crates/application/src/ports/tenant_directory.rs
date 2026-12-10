//! The tenant directory (phase 8, decisions T2, T4, T6–T8): which shard holds each tenant, the
//! tenant-less routing keys, and the shard registry. A service port, outside any shard
//! transaction.
//!
//! The production adapter (`PgTenantDirectory`) reads the catalog database; the caching
//! decorator ([`crate::tenancy::DirectoryCache`]) sits in front of it. The directory is only a
//! hint for routing: each shard's own residency decides whether a transaction for a tenant may
//! run there (T5), so a stale answer is safe.
//!
//! Uniqueness lives here: an organization has one placement, and a `short_id` (the object-key
//! prefix `t/{short_id}/`) is never issued twice across shards. A routing key belongs to one
//! tenant.

use std::fmt;
use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;
use rustdrive_domain::shard::{Placement, PlacementPolicy, RoutingKeyKind, Shard};
use rustdrive_domain::{OrgId, TenantId};

use crate::error::AppError;

/// A change notification from the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementChange {
    /// This tenant's placement was created, changed or removed.
    Tenant(TenantId),
    /// Notifications may have been lost (a reconnect, a lagging subscriber): drop everything.
    Resync,
}

/// What [`TenantDirectory::reserve_route`] did with a key the tenant may claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reservation {
    /// This call created the route: a failed shard commit gives it back.
    Fresh,
    /// The tenant held the key already (a republish, a retried or concurrent create): the
    /// route is someone else's to give back, so a failed shard commit keeps it.
    AlreadyHeld,
}

/// The catalog's change notifications, in commit order.
pub type PlacementChanges = Pin<Box<dyn Stream<Item = PlacementChange> + Send>>;

#[async_trait]
pub trait TenantDirectory: Send + Sync + fmt::Debug {
    /// Where `tenant` lives, if the catalog knows it.
    async fn placement(&self, tenant: TenantId) -> Result<Option<Placement>, AppError>;

    /// The placement of `org`'s tenant, if one was provisioned or pre-placed.
    async fn by_org(&self, org: &OrgId) -> Result<Option<Placement>, AppError>;

    /// The tenant a tenant-less key belongs to. `None` for an unknown key; the shard re-checks
    /// a known one, so a stale route ends in the same 404 as an unknown key.
    async fn route(&self, kind: RoutingKeyKind, key: &str) -> Result<Option<TenantId>, AppError>;

    /// Claims `key` for `tenant` before the shard commits the row it names, and says whether
    /// this call created the route. Claiming a key the tenant already holds succeeds
    /// ([`Reservation::AlreadyHeld`]) and restarts the route's age, so a reconciliation grace
    /// period covers the commit in flight; a key another tenant holds fails with 409
    /// (`slug_taken` for a site slug, `conflict` otherwise). A key of the wrong shape is 400
    /// `invalid`.
    async fn reserve_route(
        &self,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
    ) -> Result<Reservation, AppError>;

    /// Gives back `tenant`'s claim on `key` (a failed shard commit, a deleted row). A key the
    /// tenant does not hold is left alone.
    async fn release_route(
        &self,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
    ) -> Result<(), AppError>;

    /// The placement of `org`'s tenant, creating a `provisioning` one on the shard `policy`
    /// picks if there is none. Concurrent calls for one organization return one placement. A
    /// new placement gets a fresh tenant ID and a `short_id` no other placement holds. 503
    /// `unavailable` when no shard can take the tenant.
    async fn provision(&self, org: &OrgId, policy: &PlacementPolicy)
    -> Result<Placement, AppError>;

    /// Marks `tenant`'s `provisioning` placement `active`: its shard holds the tenant now (T8,
    /// step 3). A placement in any other state, or none, is left as it is, so a repeated or late
    /// call changes nothing.
    async fn activate(&self, tenant: TenantId) -> Result<(), AppError>;

    /// Every registered shard, by ID.
    async fn shards(&self) -> Result<Vec<Shard>, AppError>;

    /// Follows placement changes. Listening has started when this returns, so a change
    /// committed afterwards is delivered.
    async fn subscribe(&self) -> Result<PlacementChanges, AppError>;
}

/// 400 `invalid` unless `key` has `kind`'s shape. Adapters check before storing a key.
pub fn check_route_key(kind: RoutingKeyKind, key: &str) -> Result<(), AppError> {
    if kind.accepts(key) {
        Ok(())
    } else {
        Err(AppError::invalid(format!("not a valid {kind} key")))
    }
}

/// The 409 for a key another tenant holds: `slug_taken` for a site slug, `conflict` otherwise.
pub fn route_taken(kind: RoutingKeyKind) -> AppError {
    match kind {
        RoutingKeyKind::SiteSlug => AppError::slug_taken(),
        _ => AppError::conflict(format!("this {kind} key belongs to another tenant")),
    }
}
