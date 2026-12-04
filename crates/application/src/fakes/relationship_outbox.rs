use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{RelationshipBatch, TenantId};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::{OutboxEntry, OutboxId, OutboxState, RelationshipOutbox};

#[derive(Debug, Clone, Default)]
pub struct OutboxTable {
    pub entries: BTreeMap<OutboxId, OutboxEntry>,
    next: i64,
}

impl OutboxTable {
    /// Entries in `state`, oldest first.
    pub fn in_state(&self, state: OutboxState) -> Vec<&OutboxEntry> {
        self.entries.values().filter(|e| e.state == state).collect()
    }
}

impl FakeTx {
    fn pending_entry(&mut self, tenant: TenantId, id: OutboxId) -> Option<&mut OutboxEntry> {
        self.state()
            .outbox
            .entries
            .get_mut(&id)
            .filter(|e| e.tenant == tenant && e.state == OutboxState::Pending)
    }

    fn finish(&mut self, tenant: TenantId, id: OutboxId, state: OutboxState) -> bool {
        self.pending_entry(tenant, id)
            .map(|e| e.state = state)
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

    async fn mark_delivered(&mut self, tenant: TenantId, id: OutboxId) -> Result<bool, AppError> {
        Ok(self.finish(tenant, id, OutboxState::Delivered))
    }

    async fn cancel(&mut self, tenant: TenantId, id: OutboxId) -> Result<bool, AppError> {
        Ok(self.finish(tenant, id, OutboxState::Cancelled))
    }

    async fn record_failure(
        &mut self,
        tenant: TenantId,
        id: OutboxId,
        error: &str,
    ) -> Result<(), AppError> {
        if let Some(entry) = self.pending_entry(tenant, id) {
            entry.attempts += 1;
            entry.last_error = Some(error.to_owned());
        }
        Ok(())
    }

    async fn claim_pending(&mut self, limit: u32) -> Result<Vec<OutboxEntry>, AppError> {
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(self
            .state()
            .outbox
            .in_state(OutboxState::Pending)
            .into_iter()
            .take(limit)
            .cloned()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{
        ObjectRef, Relationship, RelationshipOp, ScopedSubject, ShareRole, Subject, SubjectId,
    };
    use uuid::Uuid;

    use crate::fakes::FakeWorld;
    use crate::ports::OutboxState;
    use crate::uow::UnitOfWork;

    fn batch(world: &FakeWorld, who: &str) -> rustdrive_domain::RelationshipBatch {
        let t = world.tenant();
        let file = ObjectRef::file(t, rustdrive_domain::NodeId::from_uuid(Uuid::from_u128(1)));
        let user = ScopedSubject::new(t, Subject::User(SubjectId::new(who)));
        let r = Relationship::grant(file, ShareRole::Viewer, &user).unwrap();
        rustdrive_domain::RelationshipBatch::new(vec![RelationshipOp::Write(r)]).unwrap()
    }

    #[tokio::test]
    async fn entries_are_delivered_or_cancelled_once_in_commit_order() {
        let world = FakeWorld::new();
        let t = world.tenant();
        let mut tx = world.uow.begin().await.unwrap();
        let first = tx.outbox().enqueue(&batch(&world, "a")).await.unwrap();
        let second = tx.outbox().enqueue(&batch(&world, "b")).await.unwrap();
        tx.commit().await.unwrap();

        let mut tx = world.uow.begin().await.unwrap();
        let pending = tx.outbox().claim_pending(10).await.unwrap();
        assert_eq!(
            pending.iter().map(|e| e.id).collect::<Vec<_>>(),
            [first, second]
        );
        tx.outbox()
            .record_failure(t, first, "timeout")
            .await
            .unwrap();
        assert!(tx.outbox().mark_delivered(t, first).await.unwrap());
        assert!(
            !tx.outbox().cancel(t, first).await.unwrap(),
            "already delivered"
        );
        assert!(tx.outbox().cancel(t, second).await.unwrap());
        assert!(
            !tx.outbox()
                .mark_delivered(world.other_tenant(), second)
                .await
                .unwrap(),
            "another tenant's entry"
        );
        let delivered = tx.outbox().get(t, first).await.unwrap().unwrap();
        assert_eq!(
            (delivered.state, delivered.attempts),
            (OutboxState::Delivered, 1)
        );
        assert_eq!(tx.outbox().claim_pending(10).await.unwrap(), Vec::new());
    }
}
