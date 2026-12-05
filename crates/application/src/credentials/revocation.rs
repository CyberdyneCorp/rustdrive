//! Cross-node eviction of revoked credentials (decision C4 of D-4a.6, task 1.5).
//!
//! Revoking a credential deletes its row and writes `access_key.revoked` in the same
//! transaction. Every node running the s3 or dav role follows the [`EventBus`] the way the
//! decision cache does (`authz::invalidation`): on a wake-up it reads the safe watermark, asks
//! the event log which tenants committed an `access_key.revoked` since the last watermark it
//! read, and drops those tenants' entries from its [`CredentialCache`]. The next request with
//! the revoked key misses the cache, finds no row and is refused.
//!
//! The first wake-up, a log that cannot be read, or a watermark that does not settle in
//! [`WATERMARK_WAIT`] drop every entry, and the watermark stays where it was: a missed
//! revocation must never outlive the next wake-up. The cache's own TTL bounds a lost one.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use rustdrive_domain::{EventKind, EventSeq};

use super::cache::CredentialCache;
use crate::authz::invalidation::WATERMARK_WAIT;
use crate::error::AppError;
use crate::ports::{EventBus, Wake};
use crate::uow::UnitOfWork;

/// The events that evict.
pub const REVOKING_KINDS: &[EventKind] = &[EventKind::AccessKeyRevoked];

/// How long to wait before subscribing again after the bus refused.
const RESUBSCRIBE_AFTER: Duration = Duration::from_secs(1);

/// Follows the event log for one node's credential cache.
#[derive(Debug)]
pub struct RevocationFollower {
    cache: Arc<CredentialCache>,
    uow: Arc<dyn UnitOfWork>,
    /// The last watermark read; `None` until the first read.
    seen: Option<EventSeq>,
}

impl RevocationFollower {
    pub fn new(cache: Arc<CredentialCache>, uow: Arc<dyn UnitOfWork>) -> Self {
        Self {
            cache,
            uow,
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

    /// Handles one wake-up; when the log cannot be read every entry is dropped and the error
    /// returned.
    pub async fn on_wake(&mut self, wake: Wake) -> Result<(), AppError> {
        if let (Wake::Committed(seq), Some(seen)) = (wake, self.seen)
            && seq <= seen
        {
            return Ok(());
        }
        match self.revoked_tenants().await {
            Ok(Some(tenants)) if tenants.is_empty() => Ok(()),
            Ok(Some(tenants)) => {
                self.cache.evict_tenants(&tenants);
                Ok(())
            }
            Ok(None) => {
                self.cache.evict_all();
                Ok(())
            }
            Err(err) => {
                self.cache.evict_all();
                Err(err)
            }
        }
    }

    /// The tenants with a revocation since the last watermark (`None`: unknown, on the first
    /// read); advances the watermark.
    async fn revoked_tenants(
        &mut self,
    ) -> Result<Option<Vec<rustdrive_domain::TenantId>>, AppError> {
        let mut tx = self.uow.begin().await?;
        let reader = tx.event_reader();
        let up_to = reader.safe_watermark_within(WATERMARK_WAIT).await?;
        let tenants = match self.seen {
            None => None,
            Some(after) if up_to > after => Some(
                reader
                    .tenants_with_kinds(after, up_to, REVOKING_KINDS)
                    .await?,
            ),
            Some(_) => Some(Vec::new()),
        };
        tx.rollback().await?;
        self.seen = Some(up_to);
        Ok(tenants)
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{
        Credential, CredentialKind, CredentialSecret, KeyId, NewEvent, SubjectId, TenantId,
    };
    use uuid::Uuid;

    use super::*;
    use crate::credentials::cache::{Slot, Verified};
    use crate::fakes::{FakeClock, FakeEventBus, FakeUnitOfWork};

    const T: TenantId = TenantId::from_uuid(Uuid::from_u128(0xA));
    const OTHER: TenantId = TenantId::from_uuid(Uuid::from_u128(0xB));

    fn verified(tenant: TenantId, seed: u8) -> (Slot, Verified) {
        let key = KeyId::generate(&[seed; KeyId::RANDOM_BYTES]);
        let v = Verified {
            credential: Credential {
                key_id: key.clone(),
                tenant,
                subject: SubjectId::new("alice"),
                kind: CredentialKind::S3,
                label: "k".into(),
                read_only: false,
                root: None,
                expires_at: None,
                created_at: time::OffsetDateTime::UNIX_EPOCH,
                last_used_at: None,
            },
            secret: Some(CredentialSecret::presented("s")),
        };
        (Slot::S3(key), v)
    }

    struct Node {
        uow: Arc<FakeUnitOfWork>,
        cache: Arc<CredentialCache>,
        follower: RevocationFollower,
    }

    async fn node() -> Node {
        let uow = Arc::new(FakeUnitOfWork::new(Arc::new(FakeClock::default())));
        let cache = Arc::new(CredentialCache::new(Duration::from_mins(1)));
        let mut follower = RevocationFollower::new(cache.clone(), uow.clone());
        follower.on_wake(Wake::Resync).await.unwrap();
        Node {
            uow,
            cache,
            follower,
        }
    }

    impl Node {
        fn fill(&self) -> [Slot; 2] {
            let (mine, v) = verified(T, 1);
            self.cache.put(self.cache.generation(), mine.clone(), v);
            let (theirs, v) = verified(OTHER, 2);
            self.cache.put(self.cache.generation(), theirs.clone(), v);
            [mine, theirs]
        }

        async fn commit(&self, tenant: TenantId, kind: EventKind) -> EventSeq {
            let mut tx = self.uow.begin().await.unwrap();
            let seq = tx
                .events()
                .append(&NewEvent::new(tenant, kind, None))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            seq
        }
    }

    #[tokio::test]
    async fn a_revocation_evicts_its_tenant_only() {
        let mut n = node().await;
        let [mine, theirs] = n.fill();
        let seq = n.commit(T, EventKind::AccessKeyRevoked).await;
        assert!(n.cache.get(&mine).is_some(), "stale until woken");
        n.follower.on_wake(Wake::Committed(seq)).await.unwrap();
        assert!(n.cache.get(&mine).is_none());
        assert!(n.cache.get(&theirs).is_some());
    }

    #[tokio::test]
    async fn other_events_keep_the_cache() {
        let mut n = node().await;
        let [mine, _] = n.fill();
        let seq = n.commit(T, EventKind::AccessKeyCreated).await;
        n.follower.on_wake(Wake::Committed(seq)).await.unwrap();
        assert!(n.cache.get(&mine).is_some());
    }

    #[tokio::test]
    async fn a_lost_wake_up_is_caught_up_by_the_next_one() {
        let mut n = node().await;
        let [mine, _] = n.fill();
        n.commit(T, EventKind::AccessKeyRevoked).await;
        n.follower
            .on_wake(Wake::Committed(EventSeq(0)))
            .await
            .unwrap();
        assert!(n.cache.get(&mine).is_some(), "an old seq is skipped");
        let later = n.commit(T, EventKind::FileRenamed).await;
        n.follower.on_wake(Wake::Committed(later)).await.unwrap();
        assert!(n.cache.get(&mine).is_none());
    }

    #[tokio::test]
    async fn the_first_read_and_an_unreadable_log_evict_everything() {
        let n = node().await;
        let [mine, theirs] = n.fill();
        let mut fresh = RevocationFollower::new(n.cache.clone(), n.uow.clone());
        fresh.on_wake(Wake::Resync).await.unwrap();
        assert!(n.cache.get(&mine).is_none() && n.cache.get(&theirs).is_none());

        let [mine, _] = n.fill();
        let mut down = RevocationFollower::new(n.cache.clone(), Arc::new(Down));
        down.seen = Some(EventSeq(3));
        assert!(down.on_wake(Wake::Committed(EventSeq(4))).await.is_err());
        assert_eq!(down.seen, Some(EventSeq(3)), "not advanced");
        assert!(n.cache.get(&mine).is_none());
    }

    #[derive(Debug)]
    struct Down;

    #[async_trait::async_trait]
    impl UnitOfWork for Down {
        async fn begin(&self) -> Result<Box<dyn crate::uow::Tx>, AppError> {
            Err(AppError::unavailable("down"))
        }
    }

    #[tokio::test]
    async fn the_runner_follows_the_bus() {
        let n = node().await;
        let [mine, _] = n.fill();
        let bus = Arc::new(FakeEventBus::default());
        let follower = RevocationFollower::new(n.cache.clone(), n.uow.clone());
        let task = tokio::spawn(follower.run(bus.clone(), |_| {}));
        // The first read evicts everything; refill once the runner has started.
        let evicted = async {
            loop {
                if n.cache.get(&mine).is_none() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(2), evicted)
            .await
            .unwrap();
        let [mine, _] = n.fill();
        let seq = n.commit(T, EventKind::AccessKeyRevoked).await;
        let gone = async {
            loop {
                bus.publish(seq).await.unwrap();
                if n.cache.get(&mine).is_none() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(2), gone)
            .await
            .unwrap();
        task.abort();
    }
}
