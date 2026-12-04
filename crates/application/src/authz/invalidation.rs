//! Cross-node invalidation of the decision cache (decision B7, task 2.5).
//!
//! Every node follows the [`EventBus`]. On a wake-up it reads the safe watermark, asks the
//! event log whether a graph-changing event ([`INVALIDATING_KINDS`]) committed since the last
//! watermark it read, and if so clears its [`CachedRebac`] with a quiet period as long as the
//! outbox's delivery window. The wake-up's `seq` only lets it skip what it has already read;
//! [`Wake::Resync`] (a reconnect, a lagging subscriber) re-reads from the last watermark, so a
//! lost wake-up delays a clear until the next one but never loses it. When the log cannot be
//! read, the cache is cleared anyway and the watermark stays where it was.
//!
//! The writing node does not wait for this: its relationship write goes through the cache,
//! which clears itself (`CachedRebac::write`).

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use rustdrive_domain::{EventKind, EventSeq};

use super::CachedRebac;
use crate::error::AppError;
use crate::ports::{EventBus, Wake};
use crate::uow::UnitOfWork;

/// Events whose use case changes relationships that can turn an allow into a denial: grants
/// and revocations, a node's `parent` (move, restore from trash), and drive membership.
///
/// Creations (`file.created`, `drive.created`) are left out on purpose: a new object only adds
/// access, so the worst stale answer is a denial cached for the new object before its tuples
/// landed, which expires with the TTL. Including them would clear every node's cache on
/// every upload.
pub const INVALIDATING_KINDS: &[EventKind] = &[
    EventKind::PermissionAdded,
    EventKind::PermissionRemoved,
    EventKind::FileMoved,
    EventKind::FileRestored,
    EventKind::DriveMemberAdded,
    EventKind::DriveMemberRemoved,
];

/// How long to wait before subscribing again after the bus refused.
const RESUBSCRIBE_AFTER: Duration = Duration::from_secs(1);

/// Follows the event log for one node's cache.
#[derive(Debug)]
pub struct CacheInvalidator {
    cache: CachedRebac,
    uow: Arc<dyn UnitOfWork>,
    /// The outbox's delivery window (`authz.pyloros.write_timeout_ms`).
    quiet: Duration,
    /// The last watermark read; `None` until the first read.
    seen: Option<EventSeq>,
}

impl CacheInvalidator {
    pub fn new(cache: CachedRebac, uow: Arc<dyn UnitOfWork>, quiet: Duration) -> Self {
        Self {
            cache,
            uow,
            quiet,
            seen: None,
        }
    }

    /// Runs until the bus shuts down. A refused subscription is retried; every error is
    /// passed to `report` (the caller logs it).
    pub async fn run(mut self, bus: Arc<dyn EventBus>, report: impl Fn(&AppError) + Send) {
        loop {
            match bus.subscribe().await {
                Ok(mut wakeups) => {
                    // Wake-ups may have been missed before the subscription started.
                    let mut wake = Some(Wake::Resync);
                    while let Some(w) = wake {
                        if let Err(err) = self.on_wake(w).await {
                            report(&err);
                        }
                        wake = wakeups.next().await;
                    }
                    return;
                }
                Err(err) => {
                    report(&err);
                    tokio::time::sleep(RESUBSCRIBE_AFTER).await;
                }
            }
        }
    }

    /// Handles one wake-up. When the event log cannot be read the cache is cleared anyway
    /// and the error returned.
    pub async fn on_wake(&mut self, wake: Wake) -> Result<(), AppError> {
        if let (Wake::Committed(seq), Some(seen)) = (wake, self.seen)
            && seq <= seen
        {
            return Ok(());
        }
        let changed = self.changed().await;
        if !matches!(changed, Ok(false)) {
            self.cache.invalidate_for(self.quiet);
        }
        changed.map(drop)
    }

    /// Whether a graph-changing event committed since the last watermark; advances it. Before
    /// the first read the answer is `true`: nothing is known.
    async fn changed(&mut self) -> Result<bool, AppError> {
        let mut tx = self.uow.begin().await?;
        let reader = tx.event_reader();
        let up_to = reader.safe_watermark().await?;
        let changed = match self.seen {
            None => true,
            Some(after) if up_to > after => {
                reader
                    .any_of_kinds(after, up_to, INVALIDATING_KINDS)
                    .await?
            }
            Some(_) => false,
        };
        tx.rollback().await?;
        self.seen = Some(up_to);
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::{
        Access, Check, NewEvent, NodeId, ObjectRef, Relationship, RelationshipBatch,
        RelationshipOp, ScopedSubject, ShareRole, SubjectId, TenantId,
    };
    use uuid::Uuid;

    use crate::fakes::{FakeClock, FakeEventBus, FakeRebac, FakeUnitOfWork};
    use crate::ports::{Decision, RebacPort};

    const T: TenantId = TenantId::from_uuid(Uuid::from_u128(0xA));
    const QUIET: Duration = Duration::from_millis(100);

    fn file() -> ObjectRef {
        ObjectRef::file(T, NodeId::from_uuid(Uuid::from_u128(1)))
    }

    fn read() -> Check {
        Check::new(T, SubjectId::new("u"), Access::Read, file()).unwrap()
    }

    fn grant(op: fn(Relationship) -> RelationshipOp) -> RelationshipBatch {
        let user = ScopedSubject::caller(T, SubjectId::new("u"));
        let r = Relationship::grant(file(), ShareRole::Viewer, &user).unwrap();
        RelationshipBatch::new(vec![op(r)]).unwrap()
    }

    /// One node's cache over a graph shared with the "other node" (the fake itself).
    struct Node {
        graph: Arc<FakeRebac>,
        uow: Arc<FakeUnitOfWork>,
        cache: CachedRebac,
        invalidator: CacheInvalidator,
    }

    async fn node() -> Node {
        let graph = Arc::new(FakeRebac::default());
        graph.write(&grant(RelationshipOp::Write)).await.unwrap();
        let uow = Arc::new(FakeUnitOfWork::new(Arc::new(FakeClock::default())));
        let cache = CachedRebac::new(graph.clone(), Duration::from_secs(60));
        let mut invalidator = CacheInvalidator::new(cache.clone(), uow.clone(), QUIET);
        // The first read knows nothing yet, so it clears and starts a quiet period.
        invalidator.on_wake(Wake::Resync).await.unwrap();
        tokio::time::sleep(QUIET).await;
        Node {
            graph,
            uow,
            cache,
            invalidator,
        }
    }

    impl Node {
        /// Another node commits an event (no wake-up yet).
        async fn commit(&self, kind: EventKind) -> EventSeq {
            let mut tx = self.uow.begin().await.unwrap();
            let seq = tx
                .events()
                .append(&NewEvent::new(T, kind, None))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            seq
        }

        /// Another node revokes: the event, then the graph write.
        async fn revoke(&self) -> EventSeq {
            let seq = self.commit(EventKind::PermissionRemoved).await;
            self.graph
                .write(&grant(RelationshipOp::Delete))
                .await
                .unwrap();
            seq
        }

        async fn cached_allow(&self) {
            assert_eq!(self.cache.check(&read()).await.unwrap(), Decision::Allowed);
        }

        async fn decision(&self) -> Decision {
            self.cache.check(&read()).await.unwrap()
        }
    }

    #[tokio::test]
    async fn a_revocation_on_another_node_clears_the_cache() {
        let mut n = node().await;
        n.cached_allow().await;
        let seq = n.revoke().await;
        assert_eq!(n.decision().await, Decision::Allowed, "stale until woken");
        n.invalidator.on_wake(Wake::Committed(seq)).await.unwrap();
        assert_eq!(n.decision().await, Decision::Denied);
    }

    #[tokio::test]
    async fn events_that_change_no_relationship_keep_the_cache() {
        let mut n = node().await;
        n.cached_allow().await;
        let seq = n.commit(EventKind::FileRenamed).await;
        n.invalidator.on_wake(Wake::Committed(seq)).await.unwrap();
        let calls = n.graph.calls();
        n.cached_allow().await;
        assert_eq!(n.graph.calls(), calls, "served from the cache");
    }

    #[tokio::test]
    async fn a_resync_re_reads_from_the_last_watermark() {
        let mut n = node().await;
        n.cached_allow().await;
        n.revoke().await;
        // The wake-up for the revocation was lost (a reconnect); a later unrelated one is
        // skipped by its seq, the resync catches up.
        n.invalidator
            .on_wake(Wake::Committed(EventSeq(0)))
            .await
            .unwrap();
        assert_eq!(n.decision().await, Decision::Allowed);
        n.invalidator.on_wake(Wake::Resync).await.unwrap();
        assert_eq!(n.decision().await, Decision::Denied);
    }

    #[tokio::test]
    async fn a_later_wake_up_catches_up_on_a_lost_one() {
        let mut n = node().await;
        n.cached_allow().await;
        n.revoke().await;
        let later = n.commit(EventKind::FileRenamed).await;
        n.invalidator.on_wake(Wake::Committed(later)).await.unwrap();
        assert_eq!(n.decision().await, Decision::Denied);
    }

    #[tokio::test]
    async fn nothing_is_cached_until_the_delivery_window_has_passed() {
        let mut n = node().await;
        n.cached_allow().await;
        // The event committed, but the outbox has not delivered the revocation yet.
        let seq = n.commit(EventKind::PermissionRemoved).await;
        n.invalidator.on_wake(Wake::Committed(seq)).await.unwrap();
        assert_eq!(
            n.decision().await,
            Decision::Allowed,
            "Pyloros still allows"
        );
        n.graph.write(&grant(RelationshipOp::Delete)).await.unwrap();
        assert_eq!(
            n.decision().await,
            Decision::Denied,
            "the allow was not stored"
        );

        tokio::time::sleep(QUIET).await;
        let calls = n.graph.calls();
        n.decision().await;
        n.decision().await;
        assert_eq!(n.graph.calls(), calls + 1, "cached again after the window");
    }

    /// A database that refuses every transaction.
    #[derive(Debug)]
    struct Down;

    #[async_trait::async_trait]
    impl UnitOfWork for Down {
        async fn begin(&self) -> Result<Box<dyn crate::uow::Tx>, AppError> {
            Err(AppError::unavailable("down"))
        }
    }

    #[tokio::test]
    async fn an_unreadable_log_clears_the_cache_and_keeps_the_watermark() {
        let n = node().await;
        n.cached_allow().await;
        let mut invalidator = CacheInvalidator::new(n.cache.clone(), Arc::new(Down), QUIET);
        invalidator.seen = Some(EventSeq(3));
        let err = invalidator.on_wake(Wake::Committed(EventSeq(4))).await;
        assert!(err.is_err());
        assert_eq!(invalidator.seen, Some(EventSeq(3)), "not advanced");
        let calls = n.graph.calls();
        n.cached_allow().await;
        assert_eq!(n.graph.calls(), calls + 1, "cleared");
    }

    #[tokio::test]
    async fn the_runner_follows_the_bus() {
        let n = node().await;
        n.cached_allow().await;
        let bus = Arc::new(FakeEventBus::default());
        let invalidator = CacheInvalidator::new(n.cache.clone(), n.uow.clone(), QUIET);
        let task = tokio::spawn(invalidator.run(bus.clone(), |err| panic!("{err}")));
        let seq = n.revoke().await;
        // Publish until the runner has subscribed and caught up.
        let denied = async {
            loop {
                bus.publish(seq).await.unwrap();
                if n.decision().await == Decision::Denied {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(2), denied)
            .await
            .unwrap();
        task.abort();
    }
}
