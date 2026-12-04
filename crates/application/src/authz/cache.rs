//! The decision cache (decision B7, design D-2.5): a [`RebacPort`] decorator.
//!
//! Decisions are cached per `(tenant, user, permission, object)` for `authz.cache_ttl_seconds`
//! (5 s by default). Only allows and denials are cached; an undetermined answer or an error
//! never is, so a Pyloros outage is never remembered as a decision. A relationship write
//! through this cache drops every entry before it returns (same-node revocation); other nodes
//! drop theirs when the event bus wakes them with a graph-changing event
//! ([`super::invalidation`]).
//!
//! A check that was in flight while the cache was cleared does not store its answer: the
//! answer may predate the change. Every clear bumps a generation counter, and an answer is
//! kept only if the generation did not move while it was computed.
//!
//! A clear from another node also starts a quiet period ([`CachedRebac::invalidate_for`]):
//! the event commits before the outbox delivers the relationship write to Pyloros, so for a
//! moment Pyloros still answers with the old graph. Answers are passed through but not stored
//! until the delivery window has passed.
//!
//! Dropping everything on a write is deliberately coarse: a `parent` or grant change affects
//! every descendant's decisions, which the cache cannot enumerate, and writes are rare next to
//! checks.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use moka::sync::Cache;
use rustdrive_domain::{BulkCheck, Check, Lookup, RelationshipBatch};

use crate::ports::{Decision, LookupPage, RebacError, RebacPort, ResourcePage};

/// Entries kept per process before the least recently used are evicted.
const MAX_ENTRIES: u64 = 100_000;

/// A cache of decided checks in front of another `RebacPort`.
#[derive(Debug, Clone)]
pub struct CachedRebac {
    inner: Arc<dyn RebacPort>,
    decisions: Cache<Check, Decision>,
    /// Bumped by every clear; shared by clones.
    generation: Arc<AtomicU64>,
    /// Nothing is stored before this instant; shared by clones.
    quiet_until: Arc<Mutex<Option<Instant>>>,
}

impl CachedRebac {
    pub fn new(inner: Arc<dyn RebacPort>, ttl: Duration) -> Self {
        Self {
            inner,
            decisions: Cache::builder()
                .time_to_live(ttl)
                .max_capacity(MAX_ENTRIES)
                .build(),
            generation: Arc::new(AtomicU64::new(0)),
            quiet_until: Arc::new(Mutex::new(None)),
        }
    }

    /// Drops every cached decision (a relationship changed somewhere).
    pub fn invalidate_all(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.decisions.invalidate_all();
    }

    /// Drops every cached decision and stores none for `quiet`: the change may not have
    /// reached the graph yet.
    pub fn invalidate_for(&self, quiet: Duration) {
        let until = Instant::now() + quiet;
        {
            let mut slot = self
                .quiet_until
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *slot = (*slot).max(Some(until));
        }
        self.invalidate_all();
    }

    fn quiet(&self) -> bool {
        let slot = self
            .quiet_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        slot.is_some_and(|until| Instant::now() < until)
    }

    /// The generation to pass to [`Self::remember`]; read it before asking the inner port.
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Stores a decision computed since `asked_at`, unless the cache was cleared meanwhile.
    /// Insert first, then re-read: a clear that lands between the two is seen and undone; one
    /// that lands after the re-read removes the entry itself.
    fn remember(&self, check: &Check, decision: Decision, asked_at: u64) {
        if decision == Decision::Undetermined || self.generation() != asked_at || self.quiet() {
            return;
        }
        self.decisions.insert(check.clone(), decision);
        if self.generation() != asked_at {
            self.decisions.invalidate(check);
        }
    }
}

#[async_trait]
impl RebacPort for CachedRebac {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        if let Some(hit) = self.decisions.get(check) {
            return Ok(hit);
        }
        let asked_at = self.generation();
        let decision = self.inner.check(check).await?;
        self.remember(check, decision, asked_at);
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
        if misses.is_empty() {
            return Ok(cached.into_iter().flatten().collect());
        }
        let request = BulkCheck::new(checks.tenant(), checks.user().clone(), misses)
            .map_err(|e| RebacError::Rejected(e.to_string()))?;
        let asked_at = self.generation();
        let mut fresh = self.inner.check_bulk(&request).await?.into_iter();
        let mut out = Vec::with_capacity(all.len());
        for (check, hit) in all.into_iter().zip(cached) {
            let decision = hit.unwrap_or_else(|| {
                let d = fresh.next().unwrap_or(Decision::Undetermined);
                self.remember(&check, d, asked_at);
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
        self.invalidate_all();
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

    /// A Pyloros timeout reaches the cache as `Unavailable` (the adapter bounds every call by
    /// `authz.pyloros.request_timeout_ms`): it fails closed with 503 and is never remembered.
    #[tokio::test]
    async fn a_timeout_fails_closed_and_is_never_cached() {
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
        cache.invalidate_for(Duration::from_millis(50));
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
}
