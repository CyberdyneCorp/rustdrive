use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{ObjectRef, RelationshipBatch, TenantId, Timestamp};
use uuid::Uuid;

use super::FakeTx;
use crate::error::AppError;
use crate::ports::{
    Lease, LeaseToken, OutboxClaim, OutboxEntry, OutboxId, OutboxState, RelationshipOutbox,
};

#[derive(Debug, Clone, Default)]
pub struct OutboxTable {
    pub entries: BTreeMap<OutboxId, OutboxEntry>,
    next: i64,
    next_lease: u128,
}

impl OutboxTable {
    /// Entries in `state`, oldest first.
    pub fn in_state(&self, state: OutboxState) -> Vec<&OutboxEntry> {
        self.entries.values().filter(|e| e.state == state).collect()
    }

    /// Whether an older pending entry of the tenant changes one of `entry`'s objects.
    fn behind_older_change(&self, entry: &OutboxEntry) -> bool {
        self.entries.range(..entry.id).any(|(_, older)| {
            older.tenant == entry.tenant
                && older.state == OutboxState::Pending
                && older.batch.overlaps(&entry.batch)
        })
    }

    fn lease(&mut self, id: OutboxId, until: Timestamp) -> Option<OutboxClaim> {
        self.next_lease += 1;
        let token = LeaseToken(Uuid::from_u128(self.next_lease));
        let entry = self.entries.get_mut(&id)?;
        entry.lease = Some(Lease { token, until });
        Some(OutboxClaim {
            entry: entry.clone(),
            token,
        })
    }

    /// The pending entry `claim` still holds the lease of.
    fn held(&mut self, claim: &OutboxClaim) -> Option<&mut OutboxEntry> {
        self.entries.get_mut(&claim.entry.id).filter(|e| {
            e.state == OutboxState::Pending && e.lease.is_some_and(|l| l.token == claim.token)
        })
    }
}

fn lease_free(entry: &OutboxEntry, now: Timestamp) -> bool {
    entry.lease.is_none_or(|l| l.until <= now)
}

/// The relay may take `entry`: its lease expired, or it is unleased, past the request path's
/// delivery window and past its retry time.
fn relay_may_take(entry: &OutboxEntry, now: Timestamp, older_than: Duration) -> bool {
    match entry.lease {
        Some(lease) => lease.until <= now,
        None => entry.created_at + older_than <= now && entry.retry_at.is_none_or(|t| t <= now),
    }
}

impl FakeTx {
    fn finish(&mut self, claim: &OutboxClaim, state: OutboxState) -> bool {
        self.state()
            .outbox
            .held(claim)
            .map(|e| {
                e.state = state;
                e.lease = None;
            })
            .is_some()
    }
}

#[async_trait]
impl RelationshipOutbox for FakeTx {
    async fn enqueue(&mut self, batch: &RelationshipBatch) -> Result<OutboxId, AppError> {
        let created_at = self.now();
        let table = &mut self.state().outbox;
        table.next += 1;
        let id = OutboxId(table.next);
        table.entries.insert(
            id,
            OutboxEntry {
                id,
                tenant: batch.tenant(),
                batch: batch.clone(),
                state: OutboxState::Pending,
                attempts: 0,
                last_error: None,
                created_at,
                lease: None,
                retry_at: None,
            },
        );
        Ok(id)
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: OutboxId,
    ) -> Result<Option<OutboxEntry>, AppError> {
        Ok(self
            .state()
            .outbox
            .entries
            .get(&id)
            .filter(|e| e.tenant == tenant)
            .cloned())
    }

    async fn pending_for(
        &mut self,
        tenant: TenantId,
        object: ObjectRef,
    ) -> Result<Vec<OutboxId>, AppError> {
        Ok(self
            .state()
            .outbox
            .entries
            .values()
            .filter(|e| e.tenant == tenant && e.state == OutboxState::Pending)
            .filter(|e| e.batch.objects().contains(&object))
            .map(|e| e.id)
            .collect())
    }

    async fn claim(
        &mut self,
        tenant: TenantId,
        id: OutboxId,
        lease_for: Duration,
    ) -> Result<Option<OutboxClaim>, AppError> {
        let now = self.now();
        let table = &mut self.state().outbox;
        let claimable = table.entries.get(&id).is_some_and(|e| {
            e.tenant == tenant
                && e.state == OutboxState::Pending
                && lease_free(e, now)
                && !table.behind_older_change(e)
        });
        Ok(claimable
            .then(|| table.lease(id, now + lease_for))
            .flatten())
    }

    async fn claim_pending(
        &mut self,
        older_than: Duration,
        lease_for: Duration,
        limit: u32,
    ) -> Result<Vec<OutboxClaim>, AppError> {
        let now = self.now();
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let table = &mut self.state().outbox;
        // Objects of pending entries this call does not take: later changes to them wait.
        let mut blocked: BTreeSet<(TenantId, ObjectRef)> = BTreeSet::new();
        let mut taken = Vec::new();
        for entry in table.in_state(OutboxState::Pending) {
            let objects = entry.batch.objects();
            let free = objects
                .iter()
                .all(|o| !blocked.contains(&(entry.tenant, *o)));
            if taken.len() < limit && free && relay_may_take(entry, now, older_than) {
                taken.push(entry.id);
            } else {
                blocked.extend(objects.into_iter().map(|o| (entry.tenant, o)));
            }
        }
        Ok(taken
            .into_iter()
            .filter_map(|id| table.lease(id, now + lease_for))
            .collect())
    }

    async fn mark_delivered(&mut self, claim: &OutboxClaim) -> Result<bool, AppError> {
        Ok(self.finish(claim, OutboxState::Delivered))
    }

    async fn cancel(&mut self, claim: &OutboxClaim) -> Result<bool, AppError> {
        Ok(self.finish(claim, OutboxState::Cancelled))
    }

    async fn record_failure(
        &mut self,
        claim: &OutboxClaim,
        error: &str,
        retry_after: Duration,
    ) -> Result<bool, AppError> {
        let retry_at = self.now() + retry_after;
        Ok(self
            .state()
            .outbox
            .held(claim)
            .map(|e| {
                e.attempts += 1;
                e.last_error = Some(error.to_owned());
                e.lease = None;
                e.retry_at = Some(retry_at);
            })
            .is_some())
    }

    async fn mark_failed(&mut self, claim: &OutboxClaim, error: &str) -> Result<bool, AppError> {
        Ok(self
            .state()
            .outbox
            .held(claim)
            .map(|e| {
                e.attempts += 1;
                e.last_error = Some(error.to_owned());
                e.lease = None;
                e.state = OutboxState::Failed;
            })
            .is_some())
    }

    async fn release(&mut self, claim: &OutboxClaim) -> Result<bool, AppError> {
        Ok(self
            .state()
            .outbox
            .held(claim)
            .map(|e| e.lease = None)
            .is_some())
    }

    async fn prune(&mut self, older_than: Duration, limit: u32) -> Result<u64, AppError> {
        let cutoff = self.now() - older_than;
        let entries = &mut self.state().outbox.entries;
        let doomed: Vec<OutboxId> = entries
            .values()
            .filter(|e| matches!(e.state, OutboxState::Delivered | OutboxState::Cancelled))
            .filter(|e| e.created_at < cutoff)
            .map(|e| e.id)
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .collect();
        for id in &doomed {
            entries.remove(id);
        }
        Ok(u64::try_from(doomed.len()).unwrap_or(u64::MAX))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rustdrive_domain::{
        NodeId, ObjectRef, Relationship, RelationshipBatch, RelationshipOp, ScopedSubject,
        ShareRole, SubjectId,
    };
    use uuid::Uuid;

    use crate::fakes::FakeWorld;
    use crate::ports::{OutboxClaim, OutboxId, OutboxState};
    use crate::uow::UnitOfWork;

    const LEASE: Duration = Duration::from_secs(5);
    const WINDOW: Duration = Duration::from_secs(2);

    fn relationship(world: &FakeWorld, file: u128, who: &str) -> Relationship {
        let t = world.tenant();
        let file = ObjectRef::file(t, NodeId::from_uuid(Uuid::from_u128(file)));
        let user = ScopedSubject::caller(t, SubjectId::new(who));
        Relationship::grant(file, ShareRole::Viewer, &user).unwrap()
    }

    fn grant(world: &FakeWorld, file: u128, who: &str) -> RelationshipBatch {
        let r = relationship(world, file, who);
        RelationshipBatch::new(vec![RelationshipOp::Write(r)]).unwrap()
    }

    fn revoke(world: &FakeWorld, file: u128, who: &str) -> RelationshipBatch {
        let r = relationship(world, file, who);
        RelationshipBatch::new(vec![RelationshipOp::Delete(r)]).unwrap()
    }

    async fn enqueue(world: &FakeWorld, batches: &[RelationshipBatch]) -> Vec<OutboxId> {
        let mut tx = world.uow.begin().await.unwrap();
        let mut ids = Vec::new();
        for b in batches {
            ids.push(tx.outbox().enqueue(b).await.unwrap());
        }
        tx.commit().await.unwrap();
        ids
    }

    async fn claim(world: &FakeWorld, id: OutboxId) -> Option<OutboxClaim> {
        let mut tx = world.uow.begin().await.unwrap();
        let claim = tx.outbox().claim(world.tenant(), id, LEASE).await.unwrap();
        tx.commit().await.unwrap();
        claim
    }

    async fn relay(world: &FakeWorld) -> Vec<OutboxId> {
        let mut tx = world.uow.begin().await.unwrap();
        let claims = tx.outbox().claim_pending(WINDOW, LEASE, 10).await.unwrap();
        tx.commit().await.unwrap();
        claims.into_iter().map(|c| c.entry.id).collect()
    }

    #[tokio::test]
    async fn an_entry_has_one_deliverer_and_is_finished_once() {
        let world = FakeWorld::new();
        let [id] = enqueue(&world, &[grant(&world, 1, "a")]).await[..] else {
            unreachable!()
        };
        let held = claim(&world, id)
            .await
            .expect("the request path claims its entry");
        assert_eq!(claim(&world, id).await, None, "already leased");
        world.clock.advance(WINDOW * 2);
        assert_eq!(relay(&world).await, [], "the relay waits for the lease");

        let mut tx = world.uow.begin().await.unwrap();
        assert!(
            tx.outbox()
                .record_failure(&held, "timeout", Duration::ZERO)
                .await
                .unwrap()
        );
        assert!(
            !tx.outbox().mark_delivered(&held).await.unwrap(),
            "lease released"
        );
        tx.commit().await.unwrap();
        let mut tx = world.uow.begin().await.unwrap();
        let retry = tx.outbox().claim_pending(WINDOW, LEASE, 10).await.unwrap();
        assert_eq!(retry.len(), 1);
        assert!(tx.outbox().mark_delivered(&retry[0]).await.unwrap());
        assert!(
            !tx.outbox().cancel(&retry[0]).await.unwrap(),
            "already delivered"
        );
        let entry = tx.outbox().get(world.tenant(), id).await.unwrap().unwrap();
        assert_eq!((entry.state, entry.attempts), (OutboxState::Delivered, 1));
        assert_eq!(
            tx.outbox().get(world.other_tenant(), id).await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn the_relay_leaves_young_entries_to_the_request_path_and_takes_expired_leases() {
        let world = FakeWorld::new();
        let [id] = enqueue(&world, &[grant(&world, 1, "a")]).await[..] else {
            unreachable!()
        };
        assert_eq!(relay(&world).await, [], "inside the request path's window");
        let stale = claim(&world, id).await.unwrap();
        world.clock.advance(LEASE);
        assert_eq!(relay(&world).await, [id], "the lease expired");

        let mut tx = world.uow.begin().await.unwrap();
        assert!(
            !tx.outbox().cancel(&stale).await.unwrap(),
            "a lost lease finishes nothing"
        );
    }

    #[tokio::test]
    async fn a_later_change_to_the_same_object_waits_for_the_earlier_one() {
        let world = FakeWorld::new();
        let ids = enqueue(
            &world,
            &[
                grant(&world, 1, "a"),
                revoke(&world, 1, "a"),
                grant(&world, 2, "b"),
            ],
        )
        .await;
        let (grant_1, revoke_1, grant_2) = (ids[0], ids[1], ids[2]);
        assert_eq!(
            claim(&world, revoke_1).await,
            None,
            "behind the pending grant"
        );
        assert!(claim(&world, grant_2).await.is_some(), "another object");

        // The grant's request path holds it: the relay takes neither it nor the revoke.
        let held = claim(&world, grant_1).await.unwrap();
        world.clock.advance(WINDOW);
        assert_eq!(relay(&world).await, []);

        let mut tx = world.uow.begin().await.unwrap();
        assert!(tx.outbox().mark_delivered(&held).await.unwrap());
        tx.commit().await.unwrap();
        assert!(
            claim(&world, revoke_1).await.is_some(),
            "now in commit order"
        );
    }

    #[tokio::test]
    async fn the_relay_takes_a_chain_of_changes_together_in_order() {
        let world = FakeWorld::new();
        let ids = enqueue(&world, &[grant(&world, 1, "a"), revoke(&world, 1, "a")]).await;
        world.clock.advance(WINDOW);
        assert_eq!(relay(&world).await, ids);
    }
}
