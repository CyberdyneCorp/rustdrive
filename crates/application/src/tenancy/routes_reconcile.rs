//! `catalog.routes_reconcile` (phase 8, decision T7): keeps the catalog's routing keys in step
//! with the shards' rows.
//!
//! Creating a share link, file request, access key or site reserves its key in the catalog
//! before the shard commits, and a failed commit releases it again. When the release fails
//! too, or the process dies in between, a reservation is left with no shard row; when the
//! catalog write of a release or reservation is lost the other way, a routable shard row has
//! no route. Once an hour this catalog singleton walks every active placement and, for its
//! tenant on its shard:
//!
//! - deletes each route older than the grace period ([`GRACE`], one hour) whose key no
//!   routable shard row holds: a create still in flight is younger than that, and its route
//!   stays;
//! - restores each routable shard row's missing route. A key another tenant holds in the
//!   catalog is left alone and reported (`conflicts`): the catalog is the uniqueness
//!   authority, and only an operator can tell which tenant is right.
//!
//! The catalog's routes of a tenant are read before its shard rows. A key released between
//! the two reads (a revoke, a close) is then routed in the first and gone from the second, so
//! it is left for the stale-route rule; read the other way round, its route would look lost
//! and be restored for a revoked row.
//!
//! Routable shard rows: share links not revoked, file requests not closed, every access key
//! (revoking deletes the row), sites not unpublished. A tenant that is moving or still
//! provisioning is skipped until its placement is active, and only the shard its placement
//! names is read, so a departed copy of a moved tenant never routes.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{RoutingKeyKind, ShardId};

use crate::error::AppError;
use crate::jobs::singleton::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;

/// How old a reservation without a shard row must be before it is deleted.
pub const GRACE: Duration = Duration::from_hours(1);

/// A routing key: its kind and the key itself.
pub type RouteKey = (RoutingKeyKind, String);

/// The catalog side of the reconciliation (`PgCatalogRoutes`).
#[async_trait]
pub trait CatalogRoutes: Send + Sync + fmt::Debug {
    /// The tenants whose placement is `active` on `shard`, by ID.
    async fn active_tenants(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError>;

    /// Every key `tenant` holds.
    async fn routes_of(&self, tenant: TenantId) -> Result<HashSet<RouteKey>, AppError>;

    /// Deletes `tenant`'s route `key` if it is older than `grace`; whether it was deleted.
    async fn remove_stale(
        &self,
        key: &RouteKey,
        tenant: TenantId,
        grace: Duration,
    ) -> Result<bool, AppError>;

    /// Routes `key` to `tenant` unless another tenant holds it; whether `tenant` holds it now.
    async fn restore(&self, key: &RouteKey, tenant: TenantId) -> Result<bool, AppError>;
}

/// One shard's routable rows (`PgShardRoutes`).
#[async_trait]
pub trait ShardRoutes: Send + Sync + fmt::Debug {
    /// The keys of `tenant`'s routable rows on this shard.
    async fn routable(&self, tenant: TenantId) -> Result<HashSet<RouteKey>, AppError>;
}

/// What one pass changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Stale reservations deleted.
    pub removed: u64,
    /// Missing routes restored.
    pub restored: u64,
    /// Routable rows whose key another tenant holds in the catalog.
    pub conflicts: u64,
    /// Shards that could not be read; their tenants are retried on the next pass.
    pub shards_failed: Vec<ShardId>,
}

/// The `catalog.routes_reconcile` singleton.
#[derive(Debug)]
pub struct RoutesReconcile {
    catalog: Arc<dyn CatalogRoutes>,
    shards: BTreeMap<ShardId, Arc<dyn ShardRoutes>>,
    grace: Duration,
}

impl RoutesReconcile {
    pub const NAME: &'static str = "catalog.routes_reconcile";

    /// Over the catalog and every shard this node serves.
    pub fn new(
        catalog: Arc<dyn CatalogRoutes>,
        shards: impl IntoIterator<Item = (ShardId, Arc<dyn ShardRoutes>)>,
    ) -> Self {
        Self {
            catalog,
            shards: shards.into_iter().collect(),
            grace: GRACE,
        }
    }

    /// Replaces [`GRACE`] (tests).
    #[must_use]
    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// One pass over every shard. A shard that fails is reported and the pass goes on.
    pub async fn run(&self) -> Result<ReconcileReport, AppError> {
        let mut report = ReconcileReport::default();
        for (id, shard) in &self.shards {
            if let Err(err) = self.shard(id, shard.as_ref(), &mut report).await {
                shard_failed(id, &err);
                report.shards_failed.push(id.clone());
            }
        }
        if report != ReconcileReport::default() {
            reconciled(&report);
        }
        Ok(report)
    }

    async fn shard(
        &self,
        id: &ShardId,
        shard: &dyn ShardRoutes,
        report: &mut ReconcileReport,
    ) -> Result<(), AppError> {
        for tenant in self.catalog.active_tenants(id).await? {
            // Catalog first (see the module docs).
            let routed = self.catalog.routes_of(tenant).await?;
            let routable = shard.routable(tenant).await?;
            self.tenant(tenant, &routable, &routed, report).await?;
        }
        Ok(())
    }

    async fn tenant(
        &self,
        tenant: TenantId,
        routable: &HashSet<RouteKey>,
        routed: &HashSet<RouteKey>,
        report: &mut ReconcileReport,
    ) -> Result<(), AppError> {
        for key in routed.difference(routable) {
            if self.catalog.remove_stale(key, tenant, self.grace).await? {
                report.removed += 1;
            }
        }
        for key in routable.difference(routed) {
            if self.catalog.restore(key, tenant).await? {
                report.restored += 1;
            } else {
                report.conflicts += 1;
            }
        }
        Ok(())
    }
}

fn shard_failed(shard: &ShardId, err: &AppError) {
    tracing::warn!(%shard, error = %err, "routes reconciliation of a shard failed");
}

fn reconciled(report: &ReconcileReport) {
    tracing::info!(?report, "routing keys reconciled");
}

#[async_trait]
impl SingletonTask for RoutesReconcile {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Duration::from_hours(1)
    }

    async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        self.run().await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use rustdrive_domain::OrgId;
    use rustdrive_domain::shard::{PlacementPolicy, Shard};

    use super::*;
    use crate::fakes::FakeIds;
    use crate::fakes::tenant_directory::FakeTenantDirectory;
    use crate::ports::tenant_directory::TenantDirectory;

    /// The catalog side over the fake directory; every route counts as old unless listed in
    /// `fresh`.
    #[derive(Debug)]
    struct Catalog {
        directory: Arc<FakeTenantDirectory>,
        tenants: Vec<(ShardId, TenantId)>,
        routes: Mutex<HashSet<(RouteKey, TenantId)>>,
        fresh: HashSet<RouteKey>,
    }

    #[async_trait]
    impl CatalogRoutes for Catalog {
        async fn active_tenants(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError> {
            let on = self.tenants.iter().filter(|(s, _)| s == shard);
            Ok(on.map(|(_, t)| *t).collect())
        }

        async fn routes_of(&self, tenant: TenantId) -> Result<HashSet<RouteKey>, AppError> {
            let routes = self.routes.lock().unwrap();
            let held = routes.iter().filter(|(_, t)| *t == tenant);
            Ok(held.map(|(k, _)| k.clone()).collect())
        }

        async fn remove_stale(
            &self,
            key: &RouteKey,
            tenant: TenantId,
            _grace: Duration,
        ) -> Result<bool, AppError> {
            if self.fresh.contains(key) {
                return Ok(false);
            }
            self.directory.release_route(key.0, &key.1, tenant).await?;
            Ok(self.routes.lock().unwrap().remove(&(key.clone(), tenant)))
        }

        async fn restore(&self, key: &RouteKey, tenant: TenantId) -> Result<bool, AppError> {
            if self
                .directory
                .reserve_route(key.0, &key.1, tenant)
                .await
                .is_err()
            {
                return Ok(false);
            }
            self.routes.lock().unwrap().insert((key.clone(), tenant));
            Ok(true)
        }
    }

    #[derive(Debug, Default)]
    struct Rows {
        routable: BTreeMap<TenantId, HashSet<RouteKey>>,
        down: bool,
    }

    #[async_trait]
    impl ShardRoutes for Rows {
        async fn routable(&self, tenant: TenantId) -> Result<HashSet<RouteKey>, AppError> {
            if self.down {
                return Err(AppError::unavailable("the shard is down"));
            }
            Ok(self.routable.get(&tenant).cloned().unwrap_or_default())
        }
    }

    fn slug(s: &str) -> RouteKey {
        (RoutingKeyKind::SiteSlug, s.to_owned())
    }

    async fn tenants() -> (Arc<FakeTenantDirectory>, TenantId, TenantId) {
        let directory = Arc::new(FakeTenantDirectory::new(Arc::new(FakeIds::default())));
        directory.add_shard(Shard::open(ShardId::single()));
        let policy = PlacementPolicy::LeastTenants;
        let a = directory
            .provision(&OrgId::new("a"), &policy)
            .await
            .unwrap();
        let b = directory
            .provision(&OrgId::new("b"), &policy)
            .await
            .unwrap();
        (directory, a.tenant, b.tenant)
    }

    #[tokio::test]
    async fn stale_reservations_go_missing_routes_return_and_conflicts_are_reported() {
        let (directory, a, b) = tenants().await;
        let s0 = ShardId::single();
        let s1 = ShardId::parse("s1").unwrap();
        // A holds `orphan` (no row) and `pending` (no row yet, but young); B holds `taken`.
        for (key, tenant) in [
            (slug("orphan"), a),
            (slug("pending"), a),
            (slug("taken"), b),
        ] {
            directory
                .reserve_route(key.0, &key.1, tenant)
                .await
                .unwrap();
        }
        let routes = [
            (slug("orphan"), a),
            (slug("pending"), a),
            (slug("taken"), b),
        ];
        let catalog = Arc::new(Catalog {
            directory: directory.clone(),
            tenants: vec![(s0.clone(), a), (s1.clone(), b)],
            routes: Mutex::new(routes.into_iter().collect()),
            fresh: HashSet::from([slug("pending")]),
        });
        // A's rows on s0: `docs` (route lost) and `taken` (B's in the catalog).
        let rows = Rows {
            routable: BTreeMap::from([(a, HashSet::from([slug("docs"), slug("taken")]))]),
            down: false,
        };
        let down = Rows {
            down: true,
            ..Rows::default()
        };
        let reconcile = RoutesReconcile::new(
            catalog.clone(),
            [
                (s0, Arc::new(rows) as Arc<dyn ShardRoutes>),
                (s1.clone(), Arc::new(down)),
            ],
        );
        let report = reconcile.run().await.unwrap();
        assert_eq!(
            report,
            ReconcileReport {
                removed: 1,
                restored: 1,
                conflicts: 1,
                shards_failed: vec![s1],
            }
        );
        let kind = RoutingKeyKind::SiteSlug;
        assert_eq!(directory.route(kind, "orphan").await.unwrap(), None);
        assert_eq!(directory.route(kind, "pending").await.unwrap(), Some(a));
        assert_eq!(directory.route(kind, "docs").await.unwrap(), Some(a));
        assert_eq!(directory.route(kind, "taken").await.unwrap(), Some(b));
        // Nothing left to do on the next pass but the same conflict.
        let again = reconcile.run().await.unwrap();
        assert_eq!((again.removed, again.restored, again.conflicts), (0, 0, 1));
    }

    /// A's shard rows, read while A revokes `docs`: the read still sees the link, and the
    /// revoke releases its route right after.
    #[derive(Debug)]
    struct RevokedWhileRead {
        catalog: Arc<Catalog>,
        tenant: TenantId,
    }

    #[async_trait]
    impl ShardRoutes for RevokedWhileRead {
        async fn routable(&self, tenant: TenantId) -> Result<HashSet<RouteKey>, AppError> {
            let seen = HashSet::from([slug("docs")]);
            let key = slug("docs");
            self.catalog
                .directory
                .release_route(key.0, &key.1, self.tenant)
                .await?;
            self.catalog.routes.lock().unwrap().remove(&(key, tenant));
            Ok(seen)
        }
    }

    #[tokio::test]
    async fn a_route_released_during_the_pass_is_not_restored() {
        let (directory, a, _) = tenants().await;
        let key = slug("docs");
        directory.reserve_route(key.0, &key.1, a).await.unwrap();
        let catalog = Arc::new(Catalog {
            directory: directory.clone(),
            tenants: vec![(ShardId::single(), a)],
            routes: Mutex::new(HashSet::from([(key.clone(), a)])),
            fresh: HashSet::new(),
        });
        let rows = RevokedWhileRead {
            catalog: catalog.clone(),
            tenant: a,
        };
        let reconcile = RoutesReconcile::new(
            catalog,
            [(ShardId::single(), Arc::new(rows) as Arc<dyn ShardRoutes>)],
        );
        let report = reconcile.run().await.unwrap();
        assert_eq!((report.removed, report.restored), (0, 0));
        assert_eq!(directory.route(key.0, &key.1).await.unwrap(), None);
    }

    #[test]
    fn it_is_an_hourly_catalog_singleton() {
        let catalog = Arc::new(Catalog {
            directory: Arc::new(FakeTenantDirectory::new(Arc::new(FakeIds::default()))),
            tenants: Vec::new(),
            routes: Mutex::default(),
            fresh: HashSet::new(),
        });
        let reconcile = RoutesReconcile::new(catalog, []);
        assert_eq!(reconcile.name(), "catalog.routes_reconcile");
        assert_eq!(reconcile.interval(), Duration::from_hours(1));
        assert_eq!(reconcile.grace, GRACE);
    }
}
