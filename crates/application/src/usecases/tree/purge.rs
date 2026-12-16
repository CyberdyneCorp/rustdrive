//! The trash retention purge: a singleton task (`trash.purge`) that deletes, for good, what has
//! been in the trash longer than its retention policies say, or `drive.trash_retention_days`
//! where none does (retention R2, R4), and releases its blob references. It also finishes,
//! whatever their age, the items a delete in parts left marked purging when it stopped between
//! two parts (phase 9, L16).
//!
//! Preserved items are left out by the listing, which pages with a cursor, so they neither fill a
//! page nor stop the purge of other tenants. An item is checked again in the transaction that
//! deletes it; one a hold reached in between is skipped. Nothing is deleted while automatic
//! deletion is stopped ([`AutomaticDeletion`]).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{LevelPolicy, Node, NodeId, TenantId};

use super::parts::{Deleter, is_own_trash_root};
use crate::Settings;
use crate::error::{AppError, ErrorCode};
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{Clock, ExpiredTrash, TrashRule};
use crate::retention::{
    self, AutomaticDeletion, DeletionLock, Refusal, RefusedOperation, lock_deletions,
};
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
    automatic: Option<Arc<AutomaticDeletion>>,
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
            automatic: None,
        }
    }

    /// Deletes nothing while `automatic` is stopped. Every worker sets it.
    #[must_use]
    pub fn with_automatic(mut self, automatic: Arc<AutomaticDeletion>) -> Self {
        self.automatic = Some(automatic);
        self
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
    /// between two parts when the lock is lost; the item stays purging for the next run. Fails
    /// with `retained`, leaving the item as it is, when a hold keeps anything in it (R5).
    /// Returns whether it deleted anything.
    async fn purge_one(
        &self,
        tenant: TenantId,
        id: NodeId,
        rule: TrashRule,
        guard: &mut dyn SingletonGuard,
    ) -> Result<bool, AppError> {
        let mut purged = false;
        while let Some((tx, lock, node, reason)) = self.due(tenant, id, rule).await? {
            let deleter = Deleter {
                actor: None,
                levels: self.levels.clone(),
                reason: Some(reason),
                limit: self.part_nodes,
                now: self.clock.now(),
            };
            let part = deleter.commit_part(tx, &lock, &node).await?;
            purged = true;
            if part.done || !guard.still_held().await {
                break;
            }
        }
        Ok(purged)
    }

    /// A gated transaction holding the deletion lock and item `id` locked, with the reason to
    /// delete it: expired (`trash_retention`), or left purging by a stopped delete
    /// (`delete_resumed`, also a node trashed with its folder that was deleted on its own).
    /// `None` when it is not due or its tenant is not `active` here.
    async fn due(
        &self,
        tenant: TenantId,
        id: NodeId,
        rule: TrashRule,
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
            is_own_trash_root(&node) && tx.retention_due().trash_expired(tenant, id, rule).await?;
        let reason = if expired {
            "trash_retention"
        } else if tx.tree().is_purging(tenant, id).await? {
            "delete_resumed"
        } else {
            return Ok(None);
        };
        Ok(Some((tx, lock, node, reason)))
    }

    /// Deletes one listed item; `false` when the pass must stop, because the lock is lost. A hold
    /// that landed since the listing keeps the item, and the pass goes on.
    async fn visit(
        &self,
        (tenant, id): (TenantId, NodeId),
        rule: TrashRule,
        guard: &mut dyn SingletonGuard,
    ) -> Result<bool, AppError> {
        if !guard.still_held().await {
            return Ok(false);
        }
        match self.purge_one(tenant, id, rule, guard).await {
            Ok(_) => Ok(true),
            Err(err) if err.code() == ErrorCode::Retained => {
                Refusal::new(tenant, None, RefusedOperation::PurgeTrash)
                    .on(|e| e.node_id(id))
                    .record(self.uow.as_ref())
                    .await?;
                tracing::info!(%tenant, node = %id, "trash.purge skipped a preserved item");
                Ok(true)
            }
            Err(err) => Err(err),
        }
    }

    /// Finishes what a delete in parts left behind; `false` when the pass must stop.
    async fn finish_purging(
        &self,
        rule: TrashRule,
        guard: &mut dyn SingletonGuard,
    ) -> Result<bool, AppError> {
        let mut after = None;
        loop {
            if !retention::allows(self.automatic.as_ref(), Self::NAME).await? {
                return Ok(false);
            }
            let page = {
                let mut tx = self.uow.begin().await?;
                tx.retention_due().purging_nodes(after, self.batch).await?
            };
            for item in &page {
                if !self.visit(*item, rule, guard).await? {
                    return Ok(false);
                }
            }
            after = page.last().copied();
            if page.len() < usize::from(self.batch) {
                return Ok(true);
            }
        }
    }

    /// Deletes the items whose period has passed, oldest first.
    async fn purge_expired(
        &self,
        rule: TrashRule,
        guard: &mut dyn SingletonGuard,
    ) -> Result<(), AppError> {
        let mut after: Option<ExpiredTrash> = None;
        while retention::allows(self.automatic.as_ref(), Self::NAME).await? {
            let page = {
                let mut tx = self.uow.begin().await?;
                let due = tx.retention_due();
                due.expired_trash(rule, after, self.batch).await?
            };
            for item in &page {
                if !self.visit((item.tenant, item.node), rule, guard).await? {
                    return Ok(());
                }
            }
            after = page.last().copied();
            if page.len() < usize::from(self.batch) {
                break;
            }
        }
        Ok(())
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
        let rule = TrashRule {
            at: self.clock.now(),
            installation: self.retention,
        };
        if self.finish_purging(rule, guard).await? {
            self.purge_expired(rule, guard).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{FakeSingletonLock, FakeWorld};
    use crate::jobs::{SingletonRunner, Step};
    use crate::metrics::testing::recorded;
    use crate::retention::RetentionSettings;
    use crate::retention::metrics::REFUSALS;
    use crate::retention::testing::{
        Held, lift_hold, place_hold, put_policy, rules, stopped_switch, switch,
    };
    use rustdrive_domain::retention::{PolicyScope, TrashPeriod};
    use rustdrive_domain::{EventKind, HoldTarget};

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
        let rule = TrashRule {
            at: world.clock.now(),
            installation: Duration::ZERO,
        };
        let missing = NodeId::from_uuid(uuid::Uuid::from_u128(0xDEAD));
        let mut held = Held(usize::MAX);
        assert!(
            !purge
                .purge_one(world.tenant(), missing, rule, &mut held)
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

    /// Trashes `count` new folders of `root` as `who`; returns them.
    async fn trash_items(world: &FakeWorld, who: &str, root: NodeId, count: usize) -> Vec<NodeId> {
        let mut items = Vec::new();
        for n in 0..count {
            let item = folder(world, who, root, &format!("t{n}")).await;
            let ctx = world.ctx(who);
            trash_node(&world.services, &ctx, item.id).await.unwrap();
            items.push(item.id);
        }
        items
    }

    /// A second tenant with one trashed folder; returns the folder.
    async fn other_tenants_trash(world: &FakeWorld) -> (TenantId, NodeId) {
        let (_, root) = world.personal_drive("zoe").await;
        let item = trash_items(world, "zoe", root.id, 1).await[0];
        let tenant = world.other_tenant();
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        for id in [root.id, item] {
            state.tree.nodes.get_mut(&id).unwrap().tenant = tenant;
        }
        (tenant, item)
    }

    /// Regression (R4): the purge read the 100 oldest items and stopped when none of them could
    /// be purged, so 150 held items stopped it for every tenant of the shard.
    #[tokio::test]
    async fn preserved_trash_does_not_stop_the_purge_of_another_tenant() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let held = trash_items(&world, "alice", root.id, 150).await;
        world.clock.advance(DAY);
        let (_, other) = other_tenants_trash(&world).await;
        place_hold(&world, &[HoldTarget::Drive(root.id)]).await;
        world.clock.advance(31 * DAY);

        let purge = TrashPurge::new(world.uow.clone(), world.clock.clone(), 30 * DAY);
        purge.tick(&mut Held::always()).await.unwrap();

        assert!(stored(&world, other).await.is_none(), "purged");
        for item in held {
            assert!(stored(&world, item).await.is_some(), "held");
        }
    }

    /// A hold placed after the listing: the item stays, and those after it go.
    #[tokio::test]
    async fn a_hold_that_lands_after_the_listing_keeps_the_item() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let item = trash_items(&world, "alice", root.id, 1).await[0];
        world.clock.advance(31 * DAY);
        place_hold(&world, &[HoldTarget::Folder(item)]).await;
        let rule = TrashRule {
            at: world.clock.now(),
            installation: 30 * DAY,
        };

        let (purge, mut lock) = (purge(&world), Held::always());
        let visit = purge.visit((world.tenant(), item), rule, &mut lock);
        let (goes_on, metrics) = recorded(visit).await;

        assert!(goes_on.unwrap());
        assert!(stored(&world, item).await.is_some());
        let refused = [("path", "trash.purge")];
        assert_eq!(metrics.value(REFUSALS, &refused), Some(1.0));
        let refusals = world.uow.events_of(EventKind::RetentionRefused).await;
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusals[0].payload["operation"], "trash.purge");
        assert_eq!(refusals[0].node, Some(item));
    }

    #[tokio::test]
    async fn an_item_stays_seven_days_after_its_hold_was_lifted() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let item = trash_items(&world, "alice", root.id, 1).await[0];
        let hold = place_hold(&world, &[HoldTarget::Folder(item)]).await;
        world.clock.advance(365 * DAY);
        lift_hold(&world, hold).await;

        world.clock.advance(6 * DAY);
        tick(&world).await;
        assert!(stored(&world, item).await.is_some(), "in its grace");
        world.clock.advance(2 * DAY);
        tick(&world).await;
        assert!(stored(&world, item).await.is_none());
    }

    /// Each item follows the policies of the place it was trashed from; an installation without
    /// a policy keeps its own period.
    #[tokio::test]
    async fn an_item_follows_the_policy_of_its_original_place() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let place = |name| folder(&world, "alice", root.id, name);
        let (contracts, scratch, archive, plain) = (
            place("contracts").await,
            place("scratch").await,
            place("archive").await,
            place("plain").await,
        );
        for (of, days) in [
            (&contracts, TrashPeriod::Days(365)),
            (&scratch, TrashPeriod::Days(7)),
            (&archive, TrashPeriod::Forever),
        ] {
            let scope = PolicyScope::Folder(of.id);
            put_policy(&world, world.tenant(), scope, rules(Some(days), None, None)).await;
        }
        let mut items = Vec::new();
        for of in [&contracts, &scratch, &archive, &plain] {
            items.push(trash_items(&world, "alice", of.id, 1).await[0]);
        }
        let left = || async {
            let mut left = Vec::new();
            for item in &items {
                left.push(stored(&world, *item).await.is_some());
            }
            left
        };

        world.clock.advance(7 * DAY);
        tick(&world).await;
        assert_eq!(left().await, [true, true, true, true], "exactly 7 days");
        world.clock.advance(DAY);
        tick(&world).await;
        assert_eq!(left().await, [true, false, true, true], "8 days");
        world.clock.advance(92 * DAY);
        tick(&world).await;
        assert_eq!(left().await, [true, false, true, false], "100 days");
        world.clock.advance(3650 * DAY);
        tick(&world).await;
        assert_eq!(left().await, [false, false, true, false], "forever stays");
    }

    /// A trashed folder goes with everything in it, so it waits for the longest period inside.
    #[tokio::test]
    async fn an_item_waits_for_the_period_of_a_folder_inside_it() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let outer = folder(&world, "alice", root.id, "outer").await;
        let contracts = folder(&world, "alice", outer.id, "contracts").await;
        let year = rules(Some(TrashPeriod::Days(365)), None, None);
        put_policy(
            &world,
            world.tenant(),
            PolicyScope::Folder(contracts.id),
            year,
        )
        .await;
        trash_node(&world.services, &world.ctx("alice"), outer.id)
            .await
            .unwrap();

        world.clock.advance(100 * DAY);
        tick(&world).await;
        assert!(stored(&world, contracts.id).await.is_some());
        world.clock.advance(266 * DAY);
        tick(&world).await;
        assert!(stored(&world, outer.id).await.is_none());
    }

    /// Paused, a database clock a year ahead, and one that went back (R17, R18).
    #[tokio::test]
    async fn nothing_is_purged_while_automatic_deletion_is_stopped() {
        for case in 0..3 {
            let world = FakeWorld::new();
            let (_, root) = world.personal_drive("alice").await;
            let item = trash_items(&world, "alice", root.id, 1).await[0];
            world.clock.advance(40 * DAY);
            let switch = stopped_switch(&world, case).await;
            let purge = purge(&world).with_automatic(switch);

            purge.tick(&mut Held::always()).await.unwrap();
            assert!(stored(&world, item).await.is_some(), "case {case}");
        }
    }

    #[tokio::test]
    async fn the_purge_runs_while_the_clocks_agree() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let item = trash_items(&world, "alice", root.id, 1).await[0];
        world.clock.advance(40 * DAY);
        let switch = switch(&world, RetentionSettings::default());
        let purge = purge(&world).with_automatic(switch);
        purge.tick(&mut Held::always()).await.unwrap();
        assert!(stored(&world, item).await.is_none());
    }
}
