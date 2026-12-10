//! Reserving and releasing routing keys (phase 8, decision T7): the use cases' handle on the
//! catalog's `routing_keys`.
//!
//! A share link, a file request, an access key and a live site are reached by a key that names
//! no tenant (a token hash, a key ID, a slug). With a catalog, creating one reserves its key
//! there first and then commits the shard row: the catalog is the uniqueness authority across
//! shards, and an entry point finds the key's tenant there. A shard commit that fails gives the
//! reservation back; a reservation left behind (the release failed too, or the process died)
//! is deleted by `catalog.routes_reconcile` after its grace period, which also restores a route
//! whose shard row exists but whose catalog row is missing. Revoking, closing, deleting or
//! unpublishing releases the key after the shard commit, so the key then answers like an
//! unknown one.
//!
//! Without a catalog (one shard, no directory) the shard's own unique indexes are the
//! authority and every call here does nothing.

use std::fmt;
use std::sync::Arc;

use rustdrive_domain::shard::RoutingKeyKind;
use rustdrive_domain::{TenantId, TokenHash};

use crate::error::AppError;
use crate::ports::tenant_directory::{Reservation, TenantDirectory, route_taken};

/// The catalog's routing keys, or nothing without a catalog. Clones share the directory.
#[derive(Clone, Default)]
pub struct RoutingKeys {
    directory: Option<Arc<dyn TenantDirectory>>,
}

impl fmt::Debug for RoutingKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoutingKeys")
            .field("catalog", &self.directory.is_some())
            .finish()
    }
}

impl RoutingKeys {
    /// No catalog: the shard's unique indexes decide, nothing is reserved.
    pub fn local() -> Self {
        Self::default()
    }

    /// Keys reserved in `directory`'s catalog.
    pub fn catalog(directory: Arc<dyn TenantDirectory>) -> Self {
        Self {
            directory: Some(directory),
        }
    }

    /// 409 when another tenant holds `key` (`slug_taken` for a site slug): a preview's early
    /// answer. Nothing is reserved.
    pub async fn require_free(
        &self,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
    ) -> Result<(), AppError> {
        let Some(directory) = &self.directory else {
            return Ok(());
        };
        match directory.route(kind, key).await? {
            Some(holder) if holder != tenant => Err(route_taken(kind)),
            _ => Ok(()),
        }
    }

    /// Reserves `key` for `tenant`, then runs `commit` (the shard transaction that stores the
    /// row the key names). When `commit` fails, a route this call created is given back; a key
    /// the tenant already held (a republish under the same slug, a concurrent create of the
    /// same key) is kept, since another commit may stand behind it. The catalog tells which
    /// of the two it was, atomically with the claim. 409 when another tenant holds the key;
    /// `commit` then does not run.
    pub async fn reserved<T>(
        &self,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
        commit: impl Future<Output = Result<T, AppError>>,
    ) -> Result<T, AppError> {
        let Some(directory) = &self.directory else {
            return commit.await;
        };
        let reservation = directory.reserve_route(kind, key, tenant).await?;
        let committed = commit.await;
        if committed.is_err() && reservation == Reservation::Fresh {
            self.release(kind, key, tenant).await;
        }
        committed
    }

    /// Gives `tenant`'s claim on `key` back after its shard row stopped answering (revoked,
    /// closed, deleted, unpublished). A failure is logged, not returned: the shard change is
    /// committed already, and `catalog.routes_reconcile` deletes the route later.
    pub async fn release(&self, kind: RoutingKeyKind, key: &str, tenant: TenantId) {
        let Some(directory) = &self.directory else {
            return;
        };
        if let Err(err) = directory.release_route(kind, key, tenant).await {
            tracing::warn!(
                error = %err,
                kind = kind.as_str(),
                "releasing a routing key failed; catalog.routes_reconcile will remove it",
            );
        }
    }
}

/// The shard's re-check of a routed key (T7): the row `find` returned, unless the catalog
/// routed the key to another tenant (`routed_to`, `None` without a catalog). A row of another
/// tenant is dropped with a warning, so the key answers like an unknown one: the catalog's
/// route is wrong (a bad repair, a corrupted row) and no other tenant's content is served.
pub fn routed_row<T>(
    found: Option<T>,
    tenant_of: impl Fn(&T) -> TenantId,
    routed_to: Option<TenantId>,
    kind: RoutingKeyKind,
) -> Option<T> {
    let row = found?;
    match routed_to {
        Some(routed) if tenant_of(&row) != routed => {
            tracing::warn!(
                kind = kind.as_str(),
                %routed,
                holder = %tenant_of(&row),
                "a routed key names a row of another tenant; answering as an unknown key",
            );
            None
        }
        _ => Some(row),
    }
}

/// The routing key of a share-link or file-request token: the SHA-256 the shard stores, as 64
/// lower-case hex digits.
pub fn token_key(hash: &TokenHash) -> String {
    use std::fmt::Write as _;
    hash.0
        .iter()
        .fold(String::with_capacity(64), |mut key, byte| {
            let _infallible = write!(key, "{byte:02x}");
            key
        })
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::OrgId;
    use rustdrive_domain::shard::{Placement, PlacementPolicy, Shard, ShardId};

    use super::*;
    use crate::error::ErrorCode;
    use crate::fakes::FakeIds;
    use crate::fakes::tenant_directory::FakeTenantDirectory;
    use crate::ports::tenant_directory::PlacementChanges;

    async fn catalog() -> (Arc<FakeTenantDirectory>, TenantId, TenantId) {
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

    const KIND: RoutingKeyKind = RoutingKeyKind::SiteSlug;

    #[tokio::test]
    async fn a_failed_commit_gives_a_fresh_reservation_back() {
        let (directory, a, _) = catalog().await;
        let keys = RoutingKeys::catalog(directory.clone());
        let failed = keys
            .reserved(KIND, "docs", a, async {
                Err::<(), _>(AppError::conflict("x"))
            })
            .await;
        assert!(failed.unwrap_err().is(ErrorCode::Conflict));
        assert_eq!(directory.route(KIND, "docs").await.unwrap(), None);
        keys.reserved(KIND, "docs", a, async { Ok(()) })
            .await
            .unwrap();
        assert_eq!(directory.route(KIND, "docs").await.unwrap(), Some(a));
    }

    #[tokio::test]
    async fn a_failed_commit_keeps_a_key_the_tenant_already_held() {
        let (directory, a, _) = catalog().await;
        let keys = RoutingKeys::catalog(directory.clone());
        keys.reserved(KIND, "docs", a, async { Ok(()) })
            .await
            .unwrap();
        let failed = keys
            .reserved(KIND, "docs", a, async {
                Err::<(), _>(AppError::conflict("x"))
            })
            .await;
        assert!(failed.is_err());
        assert_eq!(directory.route(KIND, "docs").await.unwrap(), Some(a));
    }

    /// The fake directory, with the first two reservations ordered: the first claims the key
    /// only once the second has arrived (its caller has done everything before the claim),
    /// and the second claims it once the first has.
    #[derive(Debug)]
    struct Interleaved {
        inner: Arc<FakeTenantDirectory>,
        calls: std::sync::atomic::AtomicUsize,
        second_arrived: tokio::sync::Notify,
        first_claimed: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl TenantDirectory for Interleaved {
        async fn placement(&self, tenant: TenantId) -> Result<Option<Placement>, AppError> {
            self.inner.placement(tenant).await
        }

        async fn by_org(&self, org: &OrgId) -> Result<Option<Placement>, AppError> {
            self.inner.by_org(org).await
        }

        async fn route(
            &self,
            kind: RoutingKeyKind,
            key: &str,
        ) -> Result<Option<TenantId>, AppError> {
            self.inner.route(kind, key).await
        }

        async fn reserve_route(
            &self,
            kind: RoutingKeyKind,
            key: &str,
            tenant: TenantId,
        ) -> Result<Reservation, AppError> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if call == 1 {
                self.second_arrived.notify_one();
                self.first_claimed.notified().await;
            } else if call == 0 {
                self.second_arrived.notified().await;
            }
            let reserved = self.inner.reserve_route(kind, key, tenant).await;
            if call == 0 {
                self.first_claimed.notify_one();
            }
            reserved
        }

        async fn release_route(
            &self,
            kind: RoutingKeyKind,
            key: &str,
            tenant: TenantId,
        ) -> Result<(), AppError> {
            self.inner.release_route(kind, key, tenant).await
        }

        async fn provision(
            &self,
            org: &OrgId,
            policy: &PlacementPolicy,
        ) -> Result<Placement, AppError> {
            self.inner.provision(org, policy).await
        }

        async fn activate(&self, tenant: TenantId) -> Result<(), AppError> {
            self.inner.activate(tenant).await
        }

        async fn shards(&self) -> Result<Vec<Shard>, AppError> {
            self.inner.shards().await
        }

        async fn subscribe(&self) -> Result<PlacementChanges, AppError> {
            self.inner.subscribe().await
        }
    }

    /// Two creates of one key by one tenant (a double-submitted publish confirm), interleaved
    /// so that neither has claimed the key before both started: the first claims and commits,
    /// the second claims and fails. The route stays the first's.
    #[tokio::test]
    async fn a_failed_concurrent_create_keeps_the_route_of_the_one_that_committed() {
        let (directory, a, _) = catalog().await;
        let interleaved = Arc::new(Interleaved {
            inner: directory.clone(),
            calls: std::sync::atomic::AtomicUsize::new(0),
            second_arrived: tokio::sync::Notify::new(),
            first_claimed: tokio::sync::Notify::new(),
        });
        let keys = RoutingKeys::catalog(interleaved);
        let first = keys.reserved(KIND, "docs", a, async { Ok::<_, AppError>(()) });
        let second = keys.reserved(KIND, "docs", a, async {
            Err::<(), _>(AppError::conflict("the confirmation was used"))
        });
        let (first, second) = tokio::join!(first, second);
        first.unwrap();
        assert!(second.unwrap_err().is(ErrorCode::Conflict));
        assert_eq!(directory.route(KIND, "docs").await.unwrap(), Some(a));
    }

    #[tokio::test]
    async fn another_tenants_key_is_taken_and_the_commit_never_runs() {
        let (directory, a, b) = catalog().await;
        let keys = RoutingKeys::catalog(directory.clone());
        keys.reserved(KIND, "docs", a, async { Ok(()) })
            .await
            .unwrap();
        assert!(
            keys.require_free(KIND, "docs", b)
                .await
                .unwrap_err()
                .is(ErrorCode::SlugTaken)
        );
        keys.require_free(KIND, "docs", a).await.unwrap();
        let ran = std::sync::atomic::AtomicBool::new(false);
        let taken = keys
            .reserved(KIND, "docs", b, async {
                ran.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            })
            .await;
        assert!(taken.unwrap_err().is(ErrorCode::SlugTaken));
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
        keys.release(KIND, "docs", b).await;
        assert_eq!(directory.route(KIND, "docs").await.unwrap(), Some(a));
        keys.release(KIND, "docs", a).await;
        assert_eq!(directory.route(KIND, "docs").await.unwrap(), None);
    }

    #[test]
    fn a_row_of_another_tenant_than_the_routed_one_is_dropped() {
        let (a, b) = (
            TenantId::from_uuid(uuid::Uuid::from_u128(1)),
            TenantId::from_uuid(uuid::Uuid::from_u128(2)),
        );
        let of = |t: &TenantId| *t;
        assert_eq!(routed_row(Some(a), of, Some(a), KIND), Some(a));
        assert_eq!(routed_row(Some(a), of, None, KIND), Some(a));
        assert_eq!(routed_row(Some(a), of, Some(b), KIND), None);
        assert_eq!(routed_row(None, of, Some(a), KIND), None);
    }

    #[test]
    fn token_keys_are_the_hash_in_lower_case_hex() {
        let key = token_key(&TokenHash([0xAB; 32]));
        assert_eq!(key, "ab".repeat(32));
        assert!(RoutingKeyKind::ShareLink.accepts(&key));
    }

    #[tokio::test]
    async fn without_a_catalog_nothing_is_reserved() {
        let keys = RoutingKeys::local();
        let tenant = TenantId::from_uuid(uuid::Uuid::from_u128(1));
        keys.require_free(KIND, "docs", tenant).await.unwrap();
        let answer = keys.reserved(KIND, "docs", tenant, async { Ok(7) }).await;
        assert_eq!(answer.unwrap(), 7);
        keys.release(KIND, "docs", tenant).await;
    }

    #[tokio::test]
    async fn a_failed_release_is_not_an_error() {
        let (directory, a, _) = catalog().await;
        let keys = RoutingKeys::catalog(directory.clone());
        keys.reserved(KIND, "docs", a, async { Ok(()) })
            .await
            .unwrap();
        directory.set_unavailable(true);
        keys.release(KIND, "docs", a).await;
        directory.set_unavailable(false);
        assert_eq!(directory.route(KIND, "docs").await.unwrap(), Some(a));
    }
}
