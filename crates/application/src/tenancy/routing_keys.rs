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
use crate::ports::tenant_directory::{TenantDirectory, route_taken};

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
    /// row the key names). When `commit` fails, a reservation this call made is given back; a
    /// key the tenant already held (a republish under the same slug) is kept. 409 when another
    /// tenant holds the key; `commit` then does not run.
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
        let held = directory.route(kind, key).await? == Some(tenant);
        directory.reserve_route(kind, key, tenant).await?;
        let committed = commit.await;
        if committed.is_err() && !held {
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
    use rustdrive_domain::shard::{PlacementPolicy, Shard, ShardId};

    use super::*;
    use crate::error::ErrorCode;
    use crate::fakes::FakeIds;
    use crate::fakes::tenant_directory::FakeTenantDirectory;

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
