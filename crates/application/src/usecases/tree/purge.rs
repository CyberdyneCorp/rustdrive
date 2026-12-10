//! The trash retention purge: a singleton task (`trash.purge`) that deletes, for good, what has
//! been in the trash longer than `drive.trash_retention_days`, and releases its blob
//! references.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{EventKind, NewEvent, NodeId, TenantId, Timestamp};

use super::remove_subtree;
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::Clock;
use crate::ports::singleton_lock::SingletonGuard;
use crate::uow::UnitOfWork;

/// Deletes expired trash, one trashed item per transaction, oldest first.
#[derive(Debug)]
pub struct TrashPurge {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    retention: Duration,
    batch: u16,
}

impl TrashPurge {
    /// The singleton's lock name.
    pub const NAME: &'static str = "trash.purge";
    /// Pause between two passes.
    pub const INTERVAL: Duration = Duration::from_mins(15);
    /// Trashed items read per batch.
    pub const BATCH: u16 = 100;

    pub fn new(uow: Arc<dyn UnitOfWork>, clock: Arc<dyn Clock>, retention: Duration) -> Self {
        Self {
            uow,
            clock,
            retention,
            batch: Self::BATCH,
        }
    }

    /// Reads `batch` items per round (tests use small batches).
    #[must_use]
    pub fn with_batch(mut self, batch: u16) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// Deletes one expired item, unless it was restored (or deleted) in the meantime or the
    /// shard no longer holds its tenant `active` (phase 8, T5). Returns whether it deleted
    /// anything.
    async fn purge_one(
        &self,
        tenant: TenantId,
        id: NodeId,
        cutoff: Timestamp,
    ) -> Result<bool, AppError> {
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(false);
        }
        let Some(node) = tx.tree().get_for_update(tenant, id).await? else {
            return Ok(false);
        };
        let expired = node
            .trash
            .as_ref()
            .is_some_and(|t| t.root == id && t.at < cutoff);
        if !expired {
            return Ok(false);
        }
        let removed = remove_subtree(tx.as_mut(), tenant, id).await?;
        let event = NewEvent::new(tenant, EventKind::FileDeleted, None)
            .node(&node)
            .field("name", node.name.as_str())
            .field("nodes", removed)
            .field("reason", "trash_retention");
        tx.events().append(&event).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn expired(&self, cutoff: Timestamp) -> Result<Vec<(TenantId, NodeId)>, AppError> {
        let mut tx = self.uow.begin().await?;
        tx.tree().trash_roots_before(cutoff, self.batch).await
    }
}

#[async_trait]
impl SingletonTask for TrashPurge {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Self::INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let cutoff = self.clock.now() - self.retention;
        loop {
            let batch = self.expired(cutoff).await?;
            let mut purged = 0;
            for (tenant, id) in &batch {
                if !guard.still_held().await {
                    return Ok(());
                }
                purged += usize::from(self.purge_one(*tenant, *id, cutoff).await?);
            }
            // A short batch was the last; a batch of only skipped items cannot repeat forever.
            if batch.len() < usize::from(self.batch) || purged == 0 {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{FakeSingletonLock, FakeWorld};
    use crate::jobs::{SingletonRunner, Step};

    use super::super::testing::{file, folder, refcount, stored};
    use super::super::{restore_node, trash_node};

    const DAY: Duration = Duration::from_hours(24);

    fn purge(world: &FakeWorld) -> TrashPurge {
        TrashPurge::new(
            world.uow.clone(),
            world.clock.clone(),
            world.services.settings.trash_retention,
        )
        .with_batch(2)
    }

    async fn tick(world: &FakeWorld) {
        let lock = Arc::new(FakeSingletonLock::default());
        let mut runner = SingletonRunner::new(lock, Arc::new(purge(world)));
        assert_eq!(runner.step().await.unwrap(), Step::Ran);
    }

    #[tokio::test]
    async fn items_older_than_the_retention_are_deleted_and_release_their_blobs() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let mut old = Vec::new();
        for name in ["a", "b", "c"] {
            let f = folder(&world, "alice", root.id, name).await;
            trash_node(&world.services, &ctx, f.id).await.unwrap();
            old.push(f.id);
        }
        let (doc, blob) = file(&world, &root, "doc.pdf", 4).await;
        trash_node(&world.services, &ctx, doc.id).await.unwrap();
        world.clock.advance(20 * DAY);
        let recent = folder(&world, "alice", root.id, "recent").await;
        trash_node(&world.services, &ctx, recent.id).await.unwrap();

        world.clock.advance(11 * DAY);
        tick(&world).await;

        for id in old.iter().chain([&doc.id]) {
            assert!(stored(&world, *id).await.is_none(), "purged after 31 days");
        }
        assert!(
            stored(&world, recent.id).await.is_some(),
            "kept after 11 days"
        );
        assert_eq!(refcount(&world, blob).await, 0);
        let events = world.uow.events_of(EventKind::FileDeleted).await;
        assert_eq!(events.len(), 4);
        assert!(events.iter().all(|e| e.actor.is_none() && e.audited));
        assert_eq!(events[0].payload["reason"], "trash_retention");
    }

    #[tokio::test]
    async fn a_restored_item_is_not_purged() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let a = folder(&world, "alice", root.id, "a").await;
        trash_node(&world.services, &ctx, a.id).await.unwrap();
        restore_node(&world.services, &ctx, a.id).await.unwrap();
        world.clock.advance(40 * DAY);

        tick(&world).await;

        assert!(stored(&world, a.id).await.is_some());
    }

    /// Phase 8 (T5): an item listed before its tenant was fenced (the fake's listing ignores
    /// residency, as a listing just before the fence does) is left alone, and so is one of a
    /// tenant the shard does not hold.
    #[tokio::test]
    async fn an_item_of_a_tenant_not_active_here_is_not_purged() {
        use crate::fakes::FakeResidency;

        for residency in [FakeResidency::Fenced, FakeResidency::NotHere] {
            let world = FakeWorld::new();
            let (_, root) = world.personal_drive("alice").await;
            let a = folder(&world, "alice", root.id, "a").await;
            trash_node(&world.services, &world.ctx("alice"), a.id)
                .await
                .unwrap();
            world.clock.advance(40 * DAY);
            world
                .uow
                .set_residency(world.tenant(), Some(residency))
                .await;

            tick(&world).await;

            assert!(stored(&world, a.id).await.is_some(), "{residency:?}");
            world.uow.set_residency(world.tenant(), None).await;
            tick(&world).await;
            assert!(stored(&world, a.id).await.is_none(), "active again");
        }
    }

    #[tokio::test]
    async fn a_skipped_item_does_not_loop() {
        let world = FakeWorld::new();
        let purge = purge(&world);
        let cutoff = world.clock.now();
        let missing = NodeId::from_uuid(uuid::Uuid::from_u128(0xDEAD));
        assert!(
            !purge
                .purge_one(world.tenant(), missing, cutoff)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn it_stops_when_the_lock_is_lost() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;
        trash_node(&world.services, &world.ctx("alice"), a.id)
            .await
            .unwrap();
        world.clock.advance(40 * DAY);

        let mut lost = Lost;
        purge(&world).tick(&mut lost).await.unwrap();

        assert!(stored(&world, a.id).await.is_some());
    }

    #[derive(Debug)]
    struct Lost;

    #[async_trait]
    impl SingletonGuard for Lost {
        async fn still_held(&mut self) -> bool {
            false
        }

        async fn release(self: Box<Self>) -> Result<(), AppError> {
            Ok(())
        }
    }
}
