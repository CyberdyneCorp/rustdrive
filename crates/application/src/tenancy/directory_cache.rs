//! The placement cache (decision T6): a [`TenantDirectory`] decorator.
//!
//! Placements are kept for [`TTL`] (30 s) and up to [`MAX_ENTRIES`]; the mapping from an
//! organization to its tenant never changes, so it is kept until evicted. A placement change
//! anywhere drops the entry here as soon as the catalog's notification arrives
//! ([`DirectoryCache::follow`]); a lost notification is covered by the TTL, and a reconnect of
//! the listener drops everything.
//!
//! When the catalog fails, an expired entry is served instead of the error. That is safe
//! because the shard's own residency gate refuses a transaction for a tenant it does not own
//! (T5), and the router then drops the entry ([`DirectoryCache::invalidate`]) and asks again.
//!
//! A read that was in flight while an entry was dropped does not keep its answer, which may
//! predate the change: every drop bumps a generation counter before it removes the entry, and
//! a read checks the generation before and after it inserts, removing its insert when the
//! generation moved since the read began.
//!
//! Site slugs are cached too, because the sites role resolves one on every page view (T7):
//! a slug's tenant for [`TTL`], a slug no tenant holds for [`UNKNOWN_SLUG_TTL`], and a stale
//! entry is served while the catalog fails. The shard re-checks every routed slug, so a stale
//! entry answers the 404 of an unknown site. A reservation or release through this cache drops
//! its slug at once. Other routing keys (tokens and key IDs, whose revocation must take effect
//! at once) and the shard registry are not cached.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use moka::sync::Cache;
use rustdrive_domain::shard::{Placement, PlacementPolicy, RoutingKeyKind, Shard};
use rustdrive_domain::{OrgId, TenantId};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::error::AppError;
use crate::ports::tenant_directory::{
    PlacementChange, PlacementChanges, Reservation, TenantDirectory,
};

/// How long a placement is served without asking the catalog again.
pub const TTL: Duration = Duration::from_secs(30);
/// How long a slug no tenant holds is answered without asking the catalog again: short, so a
/// site published on another node is served soon.
pub const UNKNOWN_SLUG_TTL: Duration = Duration::from_secs(5);
/// Entries kept per process before the least recently used are evicted.
const MAX_ENTRIES: u64 = 100_000;

/// A site slug's tenant, or `None` for a slug no tenant holds.
#[derive(Debug, Clone, Copy)]
struct CachedRoute {
    tenant: Option<TenantId>,
    fetched: Instant,
}

#[derive(Debug, Clone)]
struct Cached {
    placement: Placement,
    fetched: Instant,
}

/// A cache of placements in front of another `TenantDirectory`. Clones share the cache.
#[derive(Debug, Clone)]
pub struct DirectoryCache {
    inner: Arc<dyn TenantDirectory>,
    placements: Cache<TenantId, Cached>,
    orgs: Cache<OrgId, TenantId>,
    slugs: Cache<String, CachedRoute>,
    /// Bumped by every drop; shared by clones.
    generation: Arc<AtomicU64>,
    ttl: Duration,
}

impl DirectoryCache {
    pub fn new(inner: Arc<dyn TenantDirectory>) -> Self {
        Self::with_ttl(inner, TTL)
    }

    pub fn with_ttl(inner: Arc<dyn TenantDirectory>, ttl: Duration) -> Self {
        Self {
            inner,
            placements: Cache::new(MAX_ENTRIES),
            orgs: Cache::new(MAX_ENTRIES),
            slugs: Cache::new(MAX_ENTRIES),
            generation: Arc::default(),
            ttl,
        }
    }

    /// Drops `tenant`'s placement: a change notification, or a shard that refused the tenant.
    pub fn invalidate(&self, tenant: TenantId) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.placements.invalidate(&tenant);
    }

    /// Drops every placement.
    pub fn invalidate_all(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.placements.invalidate_all();
    }

    pub fn apply(&self, change: PlacementChange) {
        match change {
            PlacementChange::Tenant(tenant) => self.invalidate(tenant),
            PlacementChange::Resync => self.invalidate_all(),
        }
    }

    /// Starts following the catalog's notifications. Listening has started when this returns;
    /// the task runs until the notification stream ends or the handle is aborted.
    pub async fn follow(&self) -> Result<JoinHandle<()>, AppError> {
        let mut changes = self.inner.subscribe().await?;
        let cache = self.clone();
        Ok(tokio::spawn(async move {
            while let Some(change) = changes.next().await {
                cache.apply(change);
            }
        }))
    }

    /// The tenant holding site slug `slug`, from the cache while it is fresh.
    async fn site_route(&self, slug: &str) -> Result<Option<TenantId>, AppError> {
        let cached = self.slugs.get(slug);
        if let Some(hit) = cached {
            let ttl = if hit.tenant.is_some() {
                self.ttl
            } else {
                self.ttl.min(UNKNOWN_SLUG_TTL)
            };
            if hit.fetched.elapsed() < ttl {
                return Ok(hit.tenant);
            }
        }
        match self.inner.route(RoutingKeyKind::SiteSlug, slug).await {
            Ok(tenant) => {
                let fetched = Instant::now();
                self.slugs
                    .insert(slug.to_owned(), CachedRoute { tenant, fetched });
                Ok(tenant)
            }
            // Stale beats nothing: the shard re-checks the slug.
            Err(err) => cached.map(|stale| stale.tenant).ok_or(err),
        }
    }

    /// Drops a routing key this cache keeps (site slugs) after it changed through this node.
    fn forget_route(&self, kind: RoutingKeyKind, key: &str) {
        if kind == RoutingKeyKind::SiteSlug {
            self.slugs.invalidate(key);
        }
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Keeps what the catalog answered for `tenant`, unless an entry was dropped meanwhile.
    ///
    /// A drop bumps the generation before it removes the entry, so a drop that lands between
    /// the check and the insert is seen by the second check, which removes the insert again (at
    /// worst a fresh entry of another reader goes too: a cache miss).
    fn store(&self, tenant: TenantId, found: Option<&Placement>, read_at: u64) {
        let Some(placement) = found else {
            self.placements.invalidate(&tenant);
            return;
        };
        if self.generation() != read_at {
            return;
        }
        let cached = Cached {
            placement: placement.clone(),
            fetched: Instant::now(),
        };
        self.placements.insert(tenant, cached);
        if self.generation() != read_at {
            self.placements.invalidate(&tenant);
        }
    }
}

/// Counts a placement lookup in `rustdrive_routing_cache_requests_total{result}`.
fn count_lookup(result: &'static str) {
    metrics::counter!(super::ROUTING_CACHE_REQUESTS, "result" => result).increment(1);
}

#[async_trait]
impl TenantDirectory for DirectoryCache {
    async fn placement(&self, tenant: TenantId) -> Result<Option<Placement>, AppError> {
        let cached = self.placements.get(&tenant);
        if let Some(hit) = &cached
            && hit.fetched.elapsed() < self.ttl
        {
            count_lookup("hit");
            return Ok(Some(hit.placement.clone()));
        }
        let read_at = self.generation();
        match (self.inner.placement(tenant).await, cached) {
            (Ok(found), _) => {
                count_lookup("miss");
                self.store(tenant, found.as_ref(), read_at);
                Ok(found)
            }
            // Stale beats nothing: the shard's gate refuses a tenant it does not own.
            (Err(_), Some(stale)) => {
                count_lookup("stale");
                Ok(Some(stale.placement))
            }
            (Err(err), None) => {
                count_lookup("miss");
                Err(err)
            }
        }
    }

    async fn by_org(&self, org: &OrgId) -> Result<Option<Placement>, AppError> {
        if let Some(tenant) = self.orgs.get(org) {
            if let Some(placement) = self.placement(tenant).await? {
                return Ok(Some(placement));
            }
            // The placement is gone (an abandoned provisioning): ask by organization again.
            self.orgs.invalidate(org);
        }
        let read_at = self.generation();
        let found = self.inner.by_org(org).await?;
        if let Some(placement) = &found {
            self.orgs.insert(org.clone(), placement.tenant);
            self.store(placement.tenant, Some(placement), read_at);
        }
        Ok(found)
    }

    async fn route(&self, kind: RoutingKeyKind, key: &str) -> Result<Option<TenantId>, AppError> {
        match kind {
            RoutingKeyKind::SiteSlug => self.site_route(key).await,
            _ => self.inner.route(kind, key).await,
        }
    }

    async fn reserve_route(
        &self,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
    ) -> Result<Reservation, AppError> {
        let reserved = self.inner.reserve_route(kind, key, tenant).await;
        self.forget_route(kind, key);
        reserved
    }

    async fn release_route(
        &self,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
    ) -> Result<(), AppError> {
        let released = self.inner.release_route(kind, key, tenant).await;
        self.forget_route(kind, key);
        released
    }

    async fn provision(
        &self,
        org: &OrgId,
        policy: &PlacementPolicy,
    ) -> Result<Placement, AppError> {
        self.inner.provision(org, policy).await
    }

    /// Drops the cached placement too, so this node sees the new state before the catalog's
    /// notification arrives.
    async fn activate(&self, tenant: TenantId) -> Result<(), AppError> {
        let activated = self.inner.activate(tenant).await;
        self.invalidate(tenant);
        activated
    }

    async fn shards(&self) -> Result<Vec<Shard>, AppError> {
        self.inner.shards().await
    }

    async fn subscribe(&self) -> Result<PlacementChanges, AppError> {
        self.inner.subscribe().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeIds;
    use crate::fakes::tenant_directory::FakeTenantDirectory;
    use crate::tenancy::directory_contract::Harness;
    use rustdrive_domain::shard::{PlacementEpoch, Shard, ShardId};

    // The cache passes the directory contract in front of the fake.
    crate::tenant_directory_contract_tests!(async {
        Some(Harness::fake_with(|inner| {
            Arc::new(DirectoryCache::new(inner))
        }))
    });

    fn s(id: &str) -> ShardId {
        ShardId::parse(id).unwrap()
    }

    /// A fake catalog with shards `s0` and `s1`, one tenant on `s0`, and a cache over it.
    async fn setup(ttl: Duration) -> (Arc<FakeTenantDirectory>, DirectoryCache, Placement) {
        let fake = Arc::new(FakeTenantDirectory::new(Arc::new(FakeIds::default())));
        fake.add_shard(Shard::open(s("s0")));
        let placement = fake
            .provision(&OrgId::new("acme"), &PlacementPolicy::LeastTenants)
            .await
            .unwrap();
        fake.add_shard(Shard::open(s("s1")));
        let cache = DirectoryCache::with_ttl(fake.clone(), ttl);
        (fake, cache, placement)
    }

    fn moved(placement: &Placement) -> Placement {
        Placement {
            shard: s("s1"),
            epoch: placement.epoch.next(),
            ..placement.clone()
        }
    }

    const SLUG: RoutingKeyKind = RoutingKeyKind::SiteSlug;

    #[tokio::test]
    async fn a_site_slug_is_cached_for_the_ttl_and_an_unknown_one_briefly() {
        tokio::time::pause();
        let (fake, cache, placement) = setup(TTL).await;
        let tenant = placement.tenant;
        assert_eq!(cache.route(SLUG, "docs").await.unwrap(), None);
        // Reserved behind the cache's back: the unknown answer stands for UNKNOWN_SLUG_TTL.
        fake.reserve_route(SLUG, "docs", tenant).await.unwrap();
        assert_eq!(cache.route(SLUG, "docs").await.unwrap(), None);
        tokio::time::advance(UNKNOWN_SLUG_TTL).await;
        assert_eq!(cache.route(SLUG, "docs").await.unwrap(), Some(tenant));
        // A known slug is kept for the TTL, and served stale while the catalog fails.
        fake.release_route(SLUG, "docs", tenant).await.unwrap();
        assert_eq!(cache.route(SLUG, "docs").await.unwrap(), Some(tenant));
        tokio::time::advance(TTL).await;
        fake.set_unavailable(true);
        assert_eq!(cache.route(SLUG, "docs").await.unwrap(), Some(tenant));
        fake.set_unavailable(false);
        assert_eq!(cache.route(SLUG, "docs").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_change_through_the_cache_drops_its_slug_and_tokens_are_never_cached() {
        let (fake, cache, placement) = setup(TTL).await;
        let tenant = placement.tenant;
        assert_eq!(cache.route(SLUG, "docs").await.unwrap(), None);
        cache.reserve_route(SLUG, "docs", tenant).await.unwrap();
        assert_eq!(cache.route(SLUG, "docs").await.unwrap(), Some(tenant));
        cache.release_route(SLUG, "docs", tenant).await.unwrap();
        assert_eq!(cache.route(SLUG, "docs").await.unwrap(), None);
        let token = "ab".repeat(32);
        let kind = RoutingKeyKind::ShareLink;
        fake.reserve_route(kind, &token, tenant).await.unwrap();
        assert_eq!(cache.route(kind, &token).await.unwrap(), Some(tenant));
        fake.release_route(kind, &token, tenant).await.unwrap();
        assert_eq!(cache.route(kind, &token).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_cached_placement_is_served_until_the_ttl_without_a_notification() {
        tokio::time::pause();
        let (fake, cache, placement) = setup(TTL).await;
        assert_eq!(
            cache.placement(placement.tenant).await.unwrap(),
            Some(placement.clone())
        );
        // Changed behind the cache's back, with nobody following the notifications.
        fake.put_placement(moved(&placement));
        let seen = cache.placement(placement.tenant).await.unwrap().unwrap();
        assert_eq!(seen.shard, s("s0"));
        tokio::time::advance(TTL).await;
        let seen = cache.placement(placement.tenant).await.unwrap().unwrap();
        assert_eq!(seen.shard, s("s1"));
        assert_eq!(seen.epoch, PlacementEpoch(2));
    }

    #[tokio::test]
    async fn a_notification_drops_the_entry() {
        let (fake, cache, placement) = setup(TTL).await;
        let follower = cache.follow().await.unwrap();
        cache.placement(placement.tenant).await.unwrap();
        fake.put_placement(moved(&placement));
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let seen = cache.placement(placement.tenant).await.unwrap().unwrap();
            if seen.shard == s("s1") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the entry was not dropped within 2 s"
            );
            tokio::task::yield_now().await;
        }
        follower.abort();
    }

    #[tokio::test]
    async fn a_resync_drops_every_entry() {
        let (fake, cache, placement) = setup(TTL).await;
        cache.placement(placement.tenant).await.unwrap();
        fake.put_placement(moved(&placement));
        cache.apply(PlacementChange::Resync);
        let seen = cache.placement(placement.tenant).await.unwrap().unwrap();
        assert_eq!(seen.shard, s("s1"));
    }

    #[tokio::test]
    async fn an_expired_entry_is_served_while_the_catalog_fails() {
        tokio::time::pause();
        let (fake, cache, placement) = setup(TTL).await;
        cache.by_org(&placement.org).await.unwrap();
        fake.set_unavailable(true);
        tokio::time::advance(TTL * 3).await;
        assert_eq!(
            cache.placement(placement.tenant).await.unwrap(),
            Some(placement.clone())
        );
        assert_eq!(
            cache.by_org(&placement.org).await.unwrap(),
            Some(placement.clone())
        );
        // A tenant never cached has nothing to fall back on.
        let unknown = TenantId::from_uuid(uuid::Uuid::from_u128(9));
        let err = cache.placement(unknown).await.unwrap_err();
        assert_eq!(err.code(), crate::ErrorCode::Unavailable);
        // Back up: fresh answers again.
        fake.set_unavailable(false);
        fake.put_placement(moved(&placement));
        let seen = cache.placement(placement.tenant).await.unwrap().unwrap();
        assert_eq!(seen.shard, s("s1"));
    }

    #[tokio::test]
    async fn an_invalidated_entry_is_not_served_stale() {
        let (fake, cache, placement) = setup(TTL).await;
        cache.placement(placement.tenant).await.unwrap();
        cache.invalidate(placement.tenant);
        fake.set_unavailable(true);
        let err = cache.placement(placement.tenant).await.unwrap_err();
        assert_eq!(err.code(), crate::ErrorCode::Unavailable);
    }

    #[tokio::test]
    async fn a_read_racing_a_drop_does_not_store_its_answer() {
        let (_fake, cache, placement) = setup(TTL).await;
        let read_at = cache.generation();
        cache.invalidate(placement.tenant);
        cache.store(placement.tenant, Some(&placement), read_at);
        assert!(cache.placements.get(&placement.tenant).is_none());
    }

    /// A drop that lands between a read's generation check and its insert still wins: the
    /// reader, with its generation read before the drop, never leaves an entry behind.
    #[tokio::test]
    async fn a_drop_racing_a_store_from_another_thread_leaves_no_entry() {
        let (_fake, cache, placement) = setup(TTL).await;
        for _ in 0..500 {
            let read_at = cache.generation();
            let start = Arc::new(std::sync::Barrier::new(2));
            let reader = {
                let (cache, placement, start) = (cache.clone(), placement.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    for _ in 0..200 {
                        cache.store(placement.tenant, Some(&placement), read_at);
                    }
                })
            };
            start.wait();
            std::thread::yield_now();
            cache.invalidate(placement.tenant);
            reader.join().unwrap();
            assert!(
                cache.placements.get(&placement.tenant).is_none(),
                "a read from before the drop stayed cached"
            );
        }
    }
}
