//! The trash retention purge: a singleton task (`trash.purge`) that deletes, for good, what has
//! been in the trash longer than `drive.trash_retention_days`, and releases its blob
//! references. It also finishes, whatever their age, the items a delete in parts left marked
//! purging when it stopped between two parts (phase 9, L16).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{LevelPolicy, Node, NodeId, TenantId, Timestamp};

use super::parts::{Deleter, is_own_trash_root};
use crate::Settings;
use crate::error::{AppError, ErrorCode};
use crate::jobs::SingletonTask;
use crate::ports::Clock;
use crate::ports::singleton_lock::SingletonGuard;
use crate::retention::{DeletionLock, Refusal, RefusedOperation, lock_deletions};
use crate::uow::{Tx, UnitOfWork};

/// Deletes expired trash, one trashed item per transaction (a large one in parts), items left
/// purging first, then the oldest.
#[derive(Debug)]
pub struct TrashPurge {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    retention: Duration,
    batch: u16,
    part_nodes: u16,
    /// The quota level policy: purged bytes may clear a level (Q13).
    levels: LevelPolicy,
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
            part_nodes: Settings::DELETE_PART_NODES,
            levels: LevelPolicy::default(),
        }
    }

    /// Writes level events with `levels` (`quotas.warning_levels`, `quotas.hysteresis_percent`).
    #[must_use]
    pub fn with_levels(mut self, levels: LevelPolicy) -> Self {
        self.levels = levels;
        self
    }

    /// Reads `batch` items per round (tests use small batches).
    #[must_use]
    pub fn with_batch(mut self, batch: u16) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// Deletes at most `nodes` nodes per transaction (tests use small parts).
    #[must_use]
    pub fn with_part_nodes(mut self, nodes: u16) -> Self {
        self.part_nodes = nodes.max(1);
        self
    }

    /// Deletes one expired or purging item part by part, unless it was restored (or deleted)
    /// in the meantime or the shard no longer holds its tenant `active` (phase 8, T5). Stops
    /// between two parts when the lock is lost; the item stays purging for the next run.
    /// An item in which a hold keeps anything stays as it is, also a partly deleted one (R5).
    /// Returns whether it deleted anything.
    async fn purge_one(
        &self,
        tenant: TenantId,
        id: NodeId,
        cutoff: Timestamp,
        guard: &mut dyn SingletonGuard,
    ) -> Result<bool, AppError> {
        let mut purged = false;
        while let Some((tx, lock, node, reason)) = self.due(tenant, id, cutoff).await? {
            let deleter = Deleter {
                actor: None,
                levels: self.levels.clone(),
                reason: Some(reason),
                limit: self.part_nodes,
                now: self.clock.now(),
            };
            let part = match deleter.commit_part(tx, &lock, &node).await {
                Err(err) if err.code() == ErrorCode::Retained => {
                    self.record_kept(&node).await?;
                    break;
                }
                part => part?,
            };
            purged = true;
            if part.done || !guard.still_held().await {
                break;
            }
        }
        Ok(purged)
    }

    /// Records that `node`, due for deletion, was kept.
    async fn record_kept(&self, node: &Node) -> Result<(), AppError> {
        Refusal::new(node.tenant, None, RefusedOperation::PurgeTrash)
            .on(|e| e.node(node))
            .record(self.uow.as_ref())
            .await
    }

    /// A gated transaction holding the deletion lock and item `id` locked, with the reason to
    /// delete it: expired (`trash_retention`), or left purging by a stopped delete
    /// (`delete_resumed`, also a node trashed with its folder that was deleted on its own).
    /// `None` when it is not due or its tenant is not `active` here.
    async fn due(
        &self,
        tenant: TenantId,
        id: NodeId,
        cutoff: Timestamp,
    ) -> Result<Option<(Box<dyn Tx>, DeletionLock, Node, &'static str)>, AppError> {
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(None);
        }
        let lock = lock_deletions(tx.as_mut(), tenant).await?;
        let Some(node) = tx.tree().get_for_update(tenant, id).await? else {
            return Ok(None);
        };
        // A node trashed with its folder is due only when a delete in parts left it purging.
        let expired =
            is_own_trash_root(&node) && node.trash.as_ref().is_some_and(|t| t.at < cutoff);
        let reason = if expired {
            "trash_retention"
        } else if tx.tree().is_purging(tenant, id).await? {
            "delete_resumed"
        } else {
            return Ok(None);
        };
        Ok(Some((tx, lock, node, reason)))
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
                purged += usize::from(self.purge_one(*tenant, *id, cutoff, guard).await?);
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
    use rustdrive_domain::EventKind;

    use super::super::testing::{
        assert_consistent, big_folder, file, folder, node_count, refcount, stored,
    };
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
        let mut held = Held(usize::MAX);
        assert!(
            !purge
                .purge_one(world.tenant(), missing, cutoff, &mut held)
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

        let mut lost = Held(0);
        purge(&world).tick(&mut lost).await.unwrap();

        assert!(stored(&world, a.id).await.is_some());
    }

    /// Phase 9 (L16, task 8.5): an expired folder of nine nodes, two per transaction, goes in
    /// five parts, each with its audited `file.deleted`, deepest nodes first.
    #[tokio::test]
    async fn a_large_item_is_purged_in_parts_each_audited() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let (big, blobs) = big_folder(&world, root.id).await;
        trash_node(&world.services, &world.ctx("alice"), big.id)
            .await
            .unwrap();
        world.clock.advance(31 * DAY);
        let before = node_count(&world).await;

        let mut held = Held(usize::MAX);
        purge(&world)
            .with_part_nodes(2)
            .tick(&mut held)
            .await
            .unwrap();

        assert!(stored(&world, big.id).await.is_none());
        assert_eq!(node_count(&world).await, before - 9);
        for blob in blobs {
            assert_eq!(refcount(&world, blob).await, 0);
        }
        assert_consistent(&world, before).await;
        let events = world.uow.events_of(EventKind::FileDeleted).await;
        let parts: Vec<_> = events
            .iter()
            .map(|e| {
                (
                    e.payload["nodes"].clone(),
                    e.payload.get("partial").cloned(),
                )
            })
            .collect();
        let partial = Some(serde_json::Value::Bool(true));
        assert_eq!(
            parts,
            vec![
                (2.into(), partial.clone()),
                (2.into(), partial.clone()),
                (2.into(), partial.clone()),
                (2.into(), partial),
                (1.into(), None),
            ]
        );
        assert!(events.iter().all(|e| e.node == Some(big.id) && e.audited));
        assert!(
            events
                .iter()
                .all(|e| e.payload["reason"] == "trash_retention")
        );
    }

    /// A purge that loses its lock between two parts leaves a consistent tree; the item stays
    /// in the trash marked purging, cannot be restored, and the next run finishes it.
    #[tokio::test]
    async fn a_purge_stopped_between_parts_is_finished_by_the_next_run() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let (big, blobs) = big_folder(&world, root.id).await;
        trash_node(&world.services, &ctx, big.id).await.unwrap();
        world.clock.advance(31 * DAY);
        let before = node_count(&world).await;

        // Held for the item and after its first part, lost after the second.
        let mut held = Held(2);
        let purge = purge(&world).with_part_nodes(2);
        purge.tick(&mut held).await.unwrap();

        assert_eq!(node_count(&world).await, before - 4);
        assert_consistent(&world, before).await;
        assert!(is_purging(&world, big.id).await);
        let err = restore_node(&world.services, &ctx, big.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), crate::error::ErrorCode::Conflict);
        assert!(stored(&world, big.id).await.is_some(), "still in the trash");

        purge.tick(&mut Held(usize::MAX)).await.unwrap();

        assert!(stored(&world, big.id).await.is_none());
        assert_consistent(&world, before).await;
        for blob in blobs {
            assert_eq!(refcount(&world, blob).await, 0);
        }
    }

    /// A user's delete stopped between two parts (here: its third commit fails) is finished by
    /// the next purge run although the item is not expired, with `reason: delete_resumed`.
    #[tokio::test]
    async fn a_delete_stopped_between_parts_is_finished_by_the_purge_whatever_its_age() {
        let mut world = FakeWorld::new();
        world.services.settings.delete_part_nodes = 2;
        let (_, root) = world.personal_drive("alice").await;
        let (big, _) = big_folder(&world, root.id).await;
        let (young, _) = file(&world, &root, "young.pdf", 1).await;
        trash_node(&world.services, &world.ctx("alice"), young.id)
            .await
            .unwrap();
        let before = node_count(&world).await;
        world.uow.fail_commit_number(3);

        let err = super::super::delete_node(&world.services, &world.ctx("alice"), big.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), crate::error::ErrorCode::Unavailable);
        assert_eq!(node_count(&world).await, before - 4);
        assert!(is_purging(&world, big.id).await);

        tick(&world).await;

        assert!(stored(&world, big.id).await.is_none());
        assert!(stored(&world, young.id).await.is_some(), "not expired");
        assert_consistent(&world, before).await;
        let events = world.uow.events_of(EventKind::FileDeleted).await;
        let resumed: Vec<_> = events
            .iter()
            .filter(|e| {
                e.payload
                    .get("reason")
                    .is_some_and(|r| r == "delete_resumed")
            })
            .collect();
        assert_eq!(resumed.len(), 1, "the five nodes left go in one part");
        assert!(resumed.iter().all(|e| e.actor.is_none()));
    }

    /// Regression (review of task 8.5): a stopped delete of a node trashed with its folder is
    /// finished by the purge although the node is no trash root of its own; the folder, not
    /// expired, stays in the trash and can be restored once the node is gone.
    #[tokio::test]
    async fn a_stopped_delete_of_a_node_trashed_with_its_folder_is_finished_by_the_purge() {
        let mut world = FakeWorld::new();
        world.services.settings.delete_part_nodes = 2;
        let (_, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let p = folder(&world, "alice", root.id, "p").await;
        let (x, blobs) = big_folder(&world, p.id).await;
        trash_node(&world.services, &ctx, p.id).await.unwrap();
        let before = node_count(&world).await;
        world.uow.fail_commit_number(2);
        let err = super::super::delete_node(&world.services, &ctx, x.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), crate::error::ErrorCode::Unavailable);
        assert!(is_purging(&world, x.id).await);

        tick(&world).await;

        assert!(stored(&world, x.id).await.is_none());
        assert_eq!(node_count(&world).await, before - 9);
        assert_consistent(&world, before).await;
        for blob in blobs {
            assert_eq!(refcount(&world, blob).await, 0);
        }
        let resumed = world.uow.events_of(EventKind::FileDeleted).await;
        let last = resumed.last().unwrap();
        assert_eq!(last.node, Some(x.id));
        assert_eq!(last.payload["reason"], "delete_resumed");
        assert!(stored(&world, p.id).await.unwrap().trash.is_some(), "kept");
        restore_node(&world.services, &ctx, p.id).await.unwrap();
    }

    async fn is_purging(world: &FakeWorld, id: NodeId) -> bool {
        world.uow.state().await.tree.purging.contains(&id)
    }

    /// A singleton guard still held for its next `.0` checks.
    #[derive(Debug)]
    struct Held(usize);

    #[async_trait]
    impl SingletonGuard for Held {
        async fn still_held(&mut self) -> bool {
            let held = self.0 > 0;
            self.0 = self.0.saturating_sub(1);
            held
        }

        async fn release(self: Box<Self>) -> Result<(), AppError> {
            Ok(())
        }
    }
}
