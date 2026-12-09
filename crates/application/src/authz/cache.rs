//! The decision cache (decision B7, design D-2.5): a [`RebacPort`] decorator.
//!
//! Decisions are cached per `(tenant, user, permission, object)` for `authz.cache_ttl_seconds`
//! (5 s by default). Only allows and denials are cached; an undetermined answer or an error
//! never is, so a Pyloros outage is never remembered as a decision. A relationship write
//! through this cache drops its tenant's entries before it returns (same-node revocation);
//! other nodes drop theirs when the event bus wakes them with a graph-changing event of that
//! tenant ([`super::invalidation`]). Clears are per tenant, so one busy tenant does not switch
//! the cache off for the others.
//!
//! A check that was in flight while the cache was cleared does not store its answer: the
//! answer may predate the change. Every clear bumps a generation counter (one for all tenants:
//! it only costs the few answers in flight at that moment), and an answer is kept only if the
//! generation did not move while it was computed.
//!
//! A clear from another node also starts a quiet period for its tenants
//! ([`CachedRebac::invalidate_tenants_for`]): the event commits before the outbox delivers the
//! relationship write to Pyloros, so for a moment Pyloros still answers with the old graph.
//! Answers are passed through but not stored while it lasts, and neither is an answer to a
//! check *sent* during it, even if it returns after the period ended: Pyloros may have read the
//! old graph.
//!
//! Dropping a whole tenant on a write is deliberately coarse: a `parent` or grant change
//! affects every descendant's decisions, which the cache cannot enumerate, and writes are rare
//! next to checks.
//!
//! Every looked-up check counts in `rustdrive_authz_cache_requests_total{result="hit"|"miss"}`
//! (phase 7, S12).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use moka::sync::Cache;
use rustdrive_domain::{BulkCheck, Check, Lookup, RelationshipBatch, TenantId};

use crate::metrics;
use crate::ports::{Decision, LookupPage, RebacError, RebacPort, ResourcePage};

/// Entries kept per process before the least recently used are evicted.
const MAX_ENTRIES: u64 = 100_000;

/// A cache of decided checks in front of another `RebacPort`.
#[derive(Debug, Clone)]
pub struct CachedRebac {
    inner: Arc<dyn RebacPort>,
    decisions: Cache<Check, Decision>,
    /// Bumped by every clear, whatever its tenants; shared by clones.
    generation: Arc<AtomicU64>,
    /// When the quiet periods end; shared by clones.
    quiet: Arc<Mutex<QuietPeriods>>,
}

/// Quiet periods: one for every tenant (the log could not be read) and one per tenant.
#[derive(Debug, Default)]
struct QuietPeriods {
    all: Option<Instant>,
    tenants: HashMap<TenantId, Instant>,
}

impl QuietPeriods {
    fn covers(&self, tenant: TenantId, now: Instant) -> bool {
        let until = self.all.max(self.tenants.get(&tenant).copied());
        until.is_some_and(|until| now < until)
    }

    fn extend(&mut self, tenants: Option<&[TenantId]>, until: Instant) {
        let Some(tenants) = tenants else {
            self.all = self.all.max(Some(until));
            return;
        };
        // Ended periods are dropped so the map stays as small as the tenants recently changed.
        let now = Instant::now();
        self.tenants.retain(|_, end| *end > now);
        for tenant in tenants {
            let end = self.tenants.entry(*tenant).or_insert(until);
            *end = (*end).max(until);
        }
    }
}

/// What the cache knew when a check was sent; see [`CachedRebac::remember`].
#[derive(Debug, Clone, Copy)]
struct Ticket {
    generation: u64,
    /// The check's tenant was in a quiet period.
    quiet: bool,
}

impl CachedRebac {
    pub fn new(inner: Arc<dyn RebacPort>, ttl: Duration) -> Self {
        Self {
            inner,
            decisions: Cache::builder()
                .time_to_live(ttl)
                .max_capacity(MAX_ENTRIES)
                .support_invalidation_closures()
                .build(),
            generation: Arc::new(AtomicU64::new(0)),
            quiet: Arc::new(Mutex::new(QuietPeriods::default())),
        }
    }

    /// Drops every cached decision (relationships changed somewhere, tenants unknown).
    pub fn invalidate_all(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.decisions.invalidate_all();
    }

    /// Drops the cached decisions of `tenants`.
    pub fn invalidate_tenants(&self, tenants: &[TenantId]) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let tenants: HashSet<TenantId> = tenants.iter().copied().collect();
        let dropped = self
            .decisions
            .invalidate_entries_if(move |check, _| tenants.contains(&check.tenant()));
        if dropped.is_err() {
            // Not expected: the cache is built with invalidation closures.
            self.decisions.invalidate_all();
        }
    }

    /// [`Self::invalidate_all`], and stores nothing for `quiet`: the change may not have
    /// reached the graph yet.
    pub fn invalidate_all_for(&self, quiet: Duration) {
        self.start_quiet(None, quiet);
        self.invalidate_all();
    }

    /// [`Self::invalidate_tenants`], and stores nothing of `tenants` for `quiet`: the change
    /// may not have reached the graph yet.
    pub fn invalidate_tenants_for(&self, tenants: &[TenantId], quiet: Duration) {
        self.start_quiet(Some(tenants), quiet);
        self.invalidate_tenants(tenants);
    }

    /// Starts before the generation moves, so a check sent in between holds a quiet ticket.
    fn start_quiet(&self, tenants: Option<&[TenantId]>, quiet: Duration) {
        let until = Instant::now() + quiet;
        self.quiet_periods().extend(tenants, until);
    }

    fn quiet_periods(&self) -> std::sync::MutexGuard<'_, QuietPeriods> {
        self.quiet.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Take it before asking the inner port and pass it to [`Self::remember`].
    fn ticket(&self, tenant: TenantId) -> Ticket {
        let generation = self.generation();
        let quiet = self.quiet_periods().covers(tenant, Instant::now());
        Ticket { generation, quiet }
    }

    /// Stores a decision asked for with `ticket`, unless the check was sent during a quiet
    /// period or the cache was cleared since (a quiet period that started later moved the
    /// generation too). Insert first, then re-read: a clear that lands between the two is seen
    /// and undone; one that lands after the re-read removes the entry itself.
    fn remember(&self, check: &Check, decision: Decision, ticket: Ticket) {
        if decision == Decision::Undetermined
            || ticket.quiet
            || self.generation() != ticket.generation
        {
            return;
        }
        self.decisions.insert(check.clone(), decision);
        if self.generation() != ticket.generation {
            self.decisions.invalidate(check);
        }
    }
}

#[async_trait]
impl RebacPort for CachedRebac {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        if let Some(hit) = self.decisions.get(check) {
            metrics::record_cache_lookups(1, 0);
            return Ok(hit);
        }
        metrics::record_cache_lookups(0, 1);
        let ticket = self.ticket(check.tenant());
        let decision = self.inner.check(check).await?;
        self.remember(check, decision, ticket);
        Ok(decision)
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        let all: Vec<Check> = checks.checks().collect();
        let cached: Vec<Option<Decision>> = all.iter().map(|c| self.decisions.get(c)).collect();
        let misses: Vec<(_, _)> = checks
            .items()
            .iter()
            .zip(&cached)
            .filter(|(_, hit)| hit.is_none())
            .map(|(item, _)| *item)
            .collect();
        metrics::record_cache_lookups(all.len() - misses.len(), misses.len());
        if misses.is_empty() {
            return Ok(cached.into_iter().flatten().collect());
        }
        let request = BulkCheck::new(checks.tenant(), checks.user().clone(), misses)
            .map_err(|e| RebacError::Rejected(e.to_string()))?;
        let ticket = self.ticket(checks.tenant());
        let mut fresh = self.inner.check_bulk(&request).await?.into_iter();
        let mut out = Vec::with_capacity(all.len());
        for (check, hit) in all.into_iter().zip(cached) {
            let decision = hit.unwrap_or_else(|| {
                let d = fresh.next().unwrap_or(Decision::Undetermined);
                self.remember(&check, d, ticket);
                d
            });
            out.push(decision);
        }
        Ok(out)
    }

    async fn lookup_resources(
        &self,
        lookup: &Lookup,
        page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        self.inner.lookup_resources(lookup, page).await
    }

    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
        let result = self.inner.write(batch).await;
        // Also on failure: the write may have landed before the error.
        self.invalidate_tenants(&[batch.tenant()]);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::{
        Access, NodeId, ObjectRef, Relationship, RelationshipOp, ScopedSubject, ShareRole,
        SubjectId, TenantId,
    };
    use uuid::Uuid;

    use crate::error::{AppError, ErrorCode};
    use crate::fakes::FakeRebac;

    const T: TenantId = TenantId::from_uuid(Uuid::from_u128(0xA));

    fn file() -> ObjectRef {
        ObjectRef::file(T, NodeId::from_uuid(Uuid::from_u128(1)))
    }

    fn read(who: &str) -> Check {
        Check::new(T, SubjectId::new(who), Access::Read, file()).unwrap()
    }

    fn viewer(who: &str) -> RelationshipBatch {
        let user = ScopedSubject::caller(T, SubjectId::new(who));
        let r = Relationship::grant(file(), ShareRole::Viewer, &user).unwrap();
        RelationshipBatch::new(vec![RelationshipOp::Write(r)]).unwrap()
    }

    fn revoke(who: &str) -> RelationshipBatch {
        let user = ScopedSubject::caller(T, SubjectId::new(who));
        let r = Relationship::grant(file(), ShareRole::Viewer, &user).unwrap();
        RelationshipBatch::new(vec![RelationshipOp::Delete(r)]).unwrap()
    }

    fn cached() -> (Arc<FakeRebac>, CachedRebac) {
        let fake = Arc::new(FakeRebac::default());
        let cache = CachedRebac::new(fake.clone(), Duration::from_secs(5));
        (fake, cache)
    }

    #[tokio::test]
    async fn decisions_are_served_from_the_cache() {
        let (fake, cache) = cached();
        fake.write(&viewer("u")).await.unwrap();
        assert_eq!(cache.check(&read("u")).await.unwrap(), Decision::Allowed);
        assert_eq!(cache.check(&read("u")).await.unwrap(), Decision::Allowed);
        assert_eq!(fake.calls(), 2, "one write and one check");
    }

    #[tokio::test]
    async fn a_write_through_the_cache_drops_stale_allows() {
        let (fake, cache) = cached();
        cache.write(&viewer("u")).await.unwrap();
        assert_eq!(cache.check(&read("u")).await.unwrap(), Decision::Allowed);
        cache.write(&revoke("u")).await.unwrap();
        assert_eq!(cache.check(&read("u")).await.unwrap(), Decision::Denied);
        assert_eq!(fake.calls(), 4);
    }

    /// An inner port that revokes through the cache after answering a check but before the
    /// cache stores the answer: the in-flight answer predates the revocation.
    #[derive(Debug)]
    struct RevokesMidCheck {
        fake: Arc<FakeRebac>,
        cache: std::sync::OnceLock<CachedRebac>,
    }

    #[async_trait]
    impl RebacPort for RevokesMidCheck {
        async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
            let decision = self.fake.check(check).await?;
            self.cache.get().unwrap().write(&revoke("u")).await?;
            Ok(decision)
        }
        async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
            let decisions = self.fake.check_bulk(checks).await?;
            self.cache.get().unwrap().write(&revoke("u")).await?;
            Ok(decisions)
        }
        async fn lookup_resources(
            &self,
            lookup: &Lookup,
            page: &LookupPage,
        ) -> Result<ResourcePage, RebacError> {
            self.fake.lookup_resources(lookup, page).await
        }
        async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
            self.fake.write(batch).await
        }
    }

    fn racing() -> CachedRebac {
        let fake = Arc::new(FakeRebac::default());
        let inner = Arc::new(RevokesMidCheck {
            fake,
            cache: std::sync::OnceLock::new(),
        });
        let cache = CachedRebac::new(inner.clone(), Duration::from_secs(5));
        inner.cache.set(cache.clone()).unwrap();
        cache
    }

    #[tokio::test]
    async fn an_answer_in_flight_during_a_revocation_is_not_cached() {
        let cache = racing();
        cache.write(&viewer("u")).await.unwrap();
        assert_eq!(
            cache.check(&read("u")).await.unwrap(),
            Decision::Allowed,
            "answered before the revocation"
        );
        assert_eq!(cache.decisions.get(&read("u")), None, "not stored");

        cache.write(&viewer("u")).await.unwrap();
        let bulk = BulkCheck::new(T, SubjectId::new("u"), vec![(file(), Access::Read)]).unwrap();
        assert_eq!(cache.check_bulk(&bulk).await.unwrap(), [Decision::Allowed]);
        assert_eq!(cache.decisions.get(&read("u")), None, "not stored");
    }

    /// An unavailable graph (what the Pyloros adapter answers on a timeout or a 5xx) fails
    /// closed with 503 and is never remembered.
    #[tokio::test]
    async fn an_unavailable_graph_fails_closed_and_is_never_cached() {
        let (fake, cache) = cached();
        fake.write(&viewer("u")).await.unwrap();
        fake.set_unavailable(true);
        let err = cache.check(&read("u")).await.unwrap_err();
        assert_eq!(AppError::from(err).code(), ErrorCode::Unavailable);
        let bulk = BulkCheck::new(T, SubjectId::new("u"), vec![(file(), Access::Read)]).unwrap();
        let err = cache.check_bulk(&bulk).await.unwrap_err();
        assert_eq!(AppError::from(err).code(), ErrorCode::Unavailable);
        assert_eq!(cache.decisions.get(&read("u")), None);

        fake.set_unavailable(false);
        assert_eq!(cache.check(&read("u")).await.unwrap(), Decision::Allowed);
    }

    #[tokio::test]
    async fn errors_are_never_cached() {
        let (fake, cache) = cached();
        fake.set_unavailable(true);
        assert!(cache.check(&read("u")).await.is_err());
        fake.set_unavailable(false);
        assert_eq!(cache.check(&read("u")).await.unwrap(), Decision::Denied);
    }

    #[tokio::test]
    async fn a_quiet_period_passes_answers_through_without_storing_them() {
        let (fake, cache) = cached();
        fake.write(&viewer("u")).await.unwrap();
        cache.check(&read("u")).await.unwrap();
        cache.invalidate_tenants_for(&[T], Duration::from_millis(50));
        assert_eq!(cache.check(&read("u")).await.unwrap(), Decision::Allowed);
        assert_eq!(
            cache.decisions.get(&read("u")),
            None,
            "not stored while quiet"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        cache.check(&read("u")).await.unwrap();
        assert_eq!(cache.decisions.get(&read("u")), Some(Decision::Allowed));
    }

    /// An inner port that answers only after `delay`: the graph is read at once, the answer
    /// arrives later.
    #[derive(Debug)]
    struct Slow {
        fake: Arc<FakeRebac>,
        delay: Duration,
    }

    #[async_trait]
    impl RebacPort for Slow {
        async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
            let decision = self.fake.check(check).await;
            tokio::time::sleep(self.delay).await;
            decision
        }
        async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
            let decisions = self.fake.check_bulk(checks).await;
            tokio::time::sleep(self.delay).await;
            decisions
        }
        async fn lookup_resources(
            &self,
            lookup: &Lookup,
            page: &LookupPage,
        ) -> Result<ResourcePage, RebacError> {
            self.fake.lookup_resources(lookup, page).await
        }
        async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
            self.fake.write(batch).await
        }
    }

    /// A check sent during a quiet period reads the old graph (the revocation is not delivered
    /// yet) and answers after the period ended: the answer must not be stored.
    #[tokio::test]
    async fn an_answer_to_a_check_sent_while_quiet_is_not_cached() {
        let fake = Arc::new(FakeRebac::default());
        fake.write(&viewer("u")).await.unwrap();
        let slow = Arc::new(Slow {
            fake: fake.clone(),
            delay: Duration::from_millis(80),
        });
        let cache = CachedRebac::new(slow, Duration::from_secs(5));
        let quiet = Duration::from_millis(40);

        cache.invalidate_tenants_for(&[T], quiet);
        assert_eq!(cache.check(&read("u")).await.unwrap(), Decision::Allowed);
        assert!(!cache.ticket(T).quiet, "the period ended before the answer");
        assert_eq!(cache.decisions.get(&read("u")), None, "not stored");

        cache.invalidate_tenants_for(&[T], quiet);
        let bulk = BulkCheck::new(T, SubjectId::new("u"), vec![(file(), Access::Read)]).unwrap();
        assert_eq!(cache.check_bulk(&bulk).await.unwrap(), [Decision::Allowed]);
        assert_eq!(cache.decisions.get(&read("u")), None, "not stored");

        cache.check(&read("u")).await.unwrap();
        assert_eq!(cache.decisions.get(&read("u")), Some(Decision::Allowed));
    }

    const OTHER: TenantId = TenantId::from_uuid(Uuid::from_u128(0xB));

    fn other_read() -> Check {
        let object = ObjectRef::file(OTHER, NodeId::from_uuid(Uuid::from_u128(1)));
        Check::new(OTHER, SubjectId::new("u"), Access::Read, object).unwrap()
    }

    #[tokio::test]
    async fn a_clear_keeps_other_tenants_cached_and_storing() {
        let (_, cache) = cached();
        cache.check(&read("u")).await.unwrap();
        cache.check(&other_read()).await.unwrap();

        cache.invalidate_tenants_for(&[T], Duration::from_secs(60));
        assert_eq!(cache.decisions.get(&read("u")), None);
        assert_eq!(cache.decisions.get(&other_read()), Some(Decision::Denied));

        cache.invalidate_tenants(&[OTHER]);
        cache.check(&other_read()).await.unwrap();
        assert_eq!(
            cache.decisions.get(&other_read()),
            Some(Decision::Denied),
            "the other tenant is not quiet"
        );
        cache.check(&read("u")).await.unwrap();
        assert_eq!(cache.decisions.get(&read("u")), None, "this one is");
    }

    #[tokio::test]
    async fn a_write_drops_only_its_tenant() {
        let (_, cache) = cached();
        cache.check(&read("u")).await.unwrap();
        cache.check(&other_read()).await.unwrap();
        cache.write(&viewer("u")).await.unwrap();
        assert_eq!(cache.decisions.get(&read("u")), None);
        assert_eq!(cache.decisions.get(&other_read()), Some(Decision::Denied));
    }

    #[tokio::test]
    async fn a_clear_of_every_tenant_is_quiet_for_every_tenant() {
        let (_, cache) = cached();
        cache.check(&other_read()).await.unwrap();
        cache.invalidate_all_for(Duration::from_secs(60));
        assert_eq!(cache.decisions.get(&other_read()), None);
        cache.check(&other_read()).await.unwrap();
        assert_eq!(cache.decisions.get(&other_read()), None, "quiet");
    }

    #[tokio::test]
    async fn bulk_checks_ask_only_for_misses() {
        let (fake, cache) = cached();
        fake.write(&viewer("u")).await.unwrap();
        cache.check(&read("u")).await.unwrap();
        let bulk = BulkCheck::new(
            T,
            SubjectId::new("u"),
            vec![(file(), Access::Read), (file(), Access::Write)],
        )
        .unwrap();
        assert_eq!(
            cache.check_bulk(&bulk).await.unwrap(),
            [Decision::Allowed, Decision::Denied]
        );
        assert_eq!(fake.calls(), 3);
        cache.check_bulk(&bulk).await.unwrap();
        assert_eq!(fake.calls(), 3, "all hits");
    }

    /// `rustdrive_authz_cache_requests_total{result}` counts each check, bulk items included.
    #[tokio::test]
    async fn lookups_count_hits_and_misses() {
        use crate::metrics::{AUTHZ_CACHE_REQUESTS, testing::recorded};
        let (fake, cache) = cached();
        fake.write(&viewer("u")).await.unwrap();
        let bulk = BulkCheck::new(
            T,
            SubjectId::new("u"),
            vec![(file(), Access::Read), (file(), Access::Write)],
        )
        .unwrap();
        let ((), got) = recorded(async {
            cache.check(&read("u")).await.unwrap();
            cache.check(&read("u")).await.unwrap();
            cache.check_bulk(&bulk).await.unwrap();
        })
        .await;
        let hits = got.value(AUTHZ_CACHE_REQUESTS, &[("result", "hit")]);
        let misses = got.value(AUTHZ_CACHE_REQUESTS, &[("result", "miss")]);
        assert_eq!((hits, misses), (Some(2.0), Some(2.0)));
    }
}
