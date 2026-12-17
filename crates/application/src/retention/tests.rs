//! The deletion gate on every path that can meet kept content (retention task 2.1, the table's
//! P4 to P16), emptying the trash (2.2) and holds that follow moves (2.4), over the fakes. The
//! fake tree has no triggers, so a path that forgets to ask deletes here.

use std::time::Duration;

use rustdrive_domain::{Event, EventKind, HoldId, HoldTarget, Node, NodeId, SubjectId, VersionId};
use serde_json::json;

use crate::error::{AppError, ErrorCode};
use crate::fakes::{FakeSingletonLock, FakeWorld};
use crate::jobs::{SingletonRunner, Step};
use crate::metrics::testing::recorded as metered;
use crate::outbox::undo::{MoveBack, RemoveCreated};
use crate::outbox::{Compensation, GraphUndo};
use crate::ports::page::PageRequest;
use crate::retention::metrics::REFUSALS;
use crate::uow::UnitOfWork;
use crate::usecases::keys::{self, ShredTarget};
use crate::usecases::legal_holds::{HoldOn, LiftHold, PlaceHold, lift_hold, place_hold};
use crate::usecases::tree::testing::{big_folder, folder, node_count, stored};
use crate::usecases::tree::{
    EmptiedTrash, TrashPurge, UpdateNode, delete_node, empty_trash, restore_node, trash_node,
    update_node,
};
use crate::usecases::upload::testing::{provision_keys, upload_bytes};
use crate::usecases::versions::{VersionRef, delete_version};

const DAY: Duration = Duration::from_hours(24);

struct Env {
    world: FakeWorld,
    root: Node,
}

impl Env {
    async fn new() -> Self {
        let mut world = FakeWorld::new();
        world.services.settings.delete_part_nodes = 2;
        provision_keys(&world).await;
        world.join("alice").await;
        let (_, root) = world.personal_drive("alice").await;
        Self { world, root }
    }

    /// A folder of alice's in `parent`.
    async fn folder(&self, parent: &Node, name: &str) -> Node {
        folder(&self.world, "alice", parent.id, name).await
    }

    /// A file of alice's in `parent`, with its content's version.
    async fn file(&self, parent: &Node, name: &str, data: &[u8]) -> (Node, VersionId) {
        let alice = self.world.ctx("alice");
        let uploaded = upload_bytes(&self.world, &alice, parent.id, name, data).await;
        let node = uploaded.node;
        let version = node.current_version.unwrap();
        (node, version)
    }

    async fn hold(&self, on: NodeId) -> HoldId {
        let admin = self.world.admin_ctx("counsel");
        let cmd = PlaceHold {
            name: "Case 7".into(),
            reason: "litigation".into(),
            targets: vec![HoldOn::Node(on)],
        };
        let placed = place_hold(&self.world.services, &admin, cmd).await;
        placed.unwrap().hold.hold.id
    }

    async fn lift(&self, id: HoldId) {
        let admin = self.world.admin_ctx("counsel");
        let cmd = LiftHold {
            id,
            reason: "settled".into(),
            confirm_name: "Case 7".into(),
        };
        lift_hold(&self.world.services, &admin, cmd).await.unwrap();
    }

    async fn trash(&self, id: NodeId) {
        let alice = self.world.ctx("alice");
        trash_node(&self.world.services, &alice, id).await.unwrap();
    }

    async fn delete(&self, id: NodeId) -> Result<(), AppError> {
        delete_node(&self.world.services, &self.world.ctx("alice"), id).await
    }

    async fn move_to(&self, id: NodeId, parent: NodeId) {
        let alice = self.world.ctx("alice");
        let cmd = UpdateNode {
            parent: Some(parent),
            ..UpdateNode::new(id)
        };
        update_node(&self.world.services, &alice, cmd, |_| Ok(()))
            .await
            .unwrap();
    }

    async fn purge(&self) {
        let settings = &self.world.services.settings;
        let (uow, clock) = (self.world.uow.clone(), self.world.clock.clone());
        let purge = TrashPurge::new(uow, clock, settings.trash_retention).with_part_nodes(2);
        let lock = std::sync::Arc::new(FakeSingletonLock::default());
        let mut runner = SingletonRunner::new(lock, std::sync::Arc::new(purge));
        assert_eq!(runner.step().await.unwrap(), Step::Ran);
    }

    /// Everything a deletion changes: rows, reference counts, keys, usage and the outbox.
    async fn stored_state(&self) -> String {
        let s = self.world.uow.state().await;
        format!(
            "{:?}{:?}{:?}{:?}{:?}{:?}{:?}",
            s.tree, s.versions, s.blobs, s.tenants, s.usage, s.outbox, s.file_requests
        )
    }

    async fn refusals(&self) -> Vec<Event> {
        self.world.uow.events_of(EventKind::RetentionRefused).await
    }

    /// Runs `deletion`, which must be refused as `retained`, change nothing, record one audited
    /// refusal as `operation` and count it; returns that event.
    async fn refused<T: std::fmt::Debug>(
        &self,
        operation: &str,
        deletion: impl Future<Output = Result<T, AppError>>,
    ) -> Event {
        let (before, recorded) = (self.stored_state().await, self.refusals().await.len());
        let (result, metrics) = metered(deletion).await;
        let err = result.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Retained);
        let label = [("path", operation)];
        assert_eq!(metrics.value(REFUSALS, &label), Some(1.0));
        assert!(!err.detail().contains("hold"), "{}", err.detail());
        assert_eq!(self.stored_state().await, before, "{operation}");
        let refusals = self.refusals().await;
        assert_eq!(refusals.len(), recorded + 1);
        let refusal = refusals.last().unwrap().clone();
        assert!(refusal.audited);
        assert_eq!(refusal.payload["operation"], operation);
        let payload = serde_json::to_string(&refusal.payload).unwrap();
        assert!(!payload.contains("Case 7"), "{payload}");
        refusal
    }

    /// The nodes the hold got from moves.
    async fn derived(&self, hold: HoldId) -> Vec<HoldTarget> {
        let mut tx = self.world.uow.begin().await.unwrap();
        let page = PageRequest::first(50);
        let targets = tx.legal_holds().targets(self.world.tenant(), hold, &page);
        let targets = targets.await.unwrap();
        let derived = targets.items.into_iter().filter(|t| t.derived);
        derived.map(|t| t.target).collect()
    }
}

/// P5: one kept file refuses the whole folder, live or trashed, whoever asks.
#[tokio::test]
async fn deleting_a_folder_with_a_kept_file_changes_nothing() {
    let env = Env::new().await;
    let a = env.folder(&env.root, "a").await;
    let b = env.folder(&a, "b").await;
    let (kept, _) = env.file(&b, "kept.txt", b"kept").await;
    for name in ["1", "2", "3"] {
        env.file(&a, name, name.as_bytes()).await;
    }
    let hold = env.hold(kept.id).await;

    let refusal = env.refused("node.delete", env.delete(a.id)).await;
    assert_eq!(refusal.node, Some(a.id));
    assert_eq!(refusal.actor, Some(SubjectId::new("alice")));
    env.trash(a.id).await;
    env.refused("node.delete", env.delete(a.id)).await;

    env.lift(hold).await;
    env.delete(a.id).await.unwrap();
    assert!(stored(&env.world, kept.id).await.is_none());
}

/// P5 and P8: a hold placed after the first part stops the delete there. What is left is kept,
/// still purging; the purge leaves it too, in silence, and finishes 7 days after the release.
#[tokio::test]
async fn a_hold_between_two_parts_keeps_what_is_left() {
    let env = Env::new().await;
    let (big, _) = big_folder(&env.world, env.root.id).await;
    let before = node_count(&env.world).await;
    env.world.uow.fail_commit_number(2);
    let stopped = env.delete(big.id).await.unwrap_err();
    assert_eq!(stopped.code(), ErrorCode::Unavailable);
    assert_eq!(node_count(&env.world).await, before - 2);

    let admin = env.world.admin_ctx("counsel");
    let cmd = PlaceHold {
        name: "Case 7".into(),
        reason: "litigation".into(),
        targets: vec![HoldOn::Node(big.id)],
    };
    let placed = place_hold(&env.world.services, &admin, cmd).await.unwrap();
    assert_eq!(placed.partly_deleted, vec![HoldTarget::Folder(big.id)]);

    env.refused("node.delete", env.delete(big.id)).await;
    env.world.clock.advance(365 * DAY);
    let left = env.stored_state().await;
    env.purge().await;
    assert_eq!(env.stored_state().await, left);
    let refusals = env.refusals().await.len();
    assert_eq!(
        refusals, 1,
        "the user's: the purge does not list a kept item"
    );

    env.lift(placed.hold.hold.id).await;
    env.world.clock.advance(6 * DAY);
    env.purge().await;
    assert_eq!(env.stored_state().await, left, "the release grace");
    env.world.clock.advance(2 * DAY);
    env.purge().await;
    assert_eq!(node_count(&env.world).await, before - 9);
}

/// P6 (task 2.2): ten items, two of them kept, one for a file deep inside it.
#[tokio::test]
async fn emptying_the_trash_keeps_what_is_held_and_counts_it() {
    let env = Env::new().await;
    let mut items = Vec::new();
    for n in 0..10 {
        let item = env.folder(&env.root, &format!("item {n}")).await;
        let inner = env.folder(&item, "inner").await;
        let (file, _) = env.file(&inner, "f.txt", &[n]).await;
        env.trash(item.id).await;
        items.push((item.id, file.id));
    }
    let first = env.hold(items[3].0).await;
    let second = env.hold(items[7].1).await;
    let alice = env.world.ctx("alice");
    let empty = || empty_trash(&env.world.services, &alice, env.root.drive);

    let emptied = empty().await.unwrap();

    assert_eq!(emptied, EmptiedTrash { items: 8, kept: 2 });
    for (n, (item, file)) in items.iter().enumerate() {
        let left = stored(&env.world, *file).await.is_some();
        assert_eq!(left, [3, 7].contains(&n), "{n}");
        assert_eq!(stored(&env.world, *item).await.is_some(), left);
    }
    let refusals = env.refusals().await;
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0].payload["operation"], "trash.empty");
    assert_eq!(refusals[0].payload["kept"], 2);
    let shown = env.world.uow.events_of(EventKind::TrashEmptied).await;
    assert_eq!(shown[0].payload["items"], 8);
    assert!(
        !shown[0].payload.contains_key("kept"),
        "readers of the drive see this event"
    );

    env.lift(first).await;
    env.lift(second).await;
    let emptied = empty().await.unwrap();
    assert_eq!(emptied, EmptiedTrash { items: 2, kept: 0 });
    assert_eq!(env.refusals().await.len(), 1, "nothing was kept");
}

/// P9: a version of a held file, and one a held user created in another drive.
#[tokio::test]
async fn deleting_a_kept_version_changes_nothing() {
    let env = Env::new().await;
    let (file, first) = env.file(&env.root, "f.txt", b"one").await;
    let target = crate::usecases::upload::target_from(None, None, Some(file.id)).unwrap();
    let alice = env.world.ctx("alice");
    crate::usecases::upload::testing::upload_to(&env.world, &alice, target, b"two").await;
    let version = VersionRef {
        file: file.id,
        version: first,
    };
    let hold = env.hold(file.id).await;

    let delete = || delete_version(&env.world.services, &alice, version);
    let refusal = env.refused("version.delete", delete()).await;
    assert_eq!(refusal.node, Some(file.id));
    assert_eq!(refusal.payload["version"], first.to_string());

    env.lift(hold).await;
    delete().await.unwrap();
}

/// P13: the undo of an upload into a held folder keeps the file, for the relay to finish.
#[tokio::test]
async fn undoing_a_creation_keeps_a_held_node() {
    let env = Env::new().await;
    let a = env.folder(&env.root, "a").await;
    let hold = env.hold(a.id).await;
    let (file, _) = env.file(&a, "f.txt", b"new").await;
    let undo = RemoveCreated::new(&env.world.ctx("alice"), vec![file.clone()], None);
    let run = || async {
        let mut tx = env.world.uow.begin().await.unwrap();
        let outcome = undo.undo(tx.as_mut()).await.unwrap();
        tx.commit().await.unwrap();
        outcome
    };
    let before = env.stored_state().await;

    assert_eq!(run().await, GraphUndo::Keep);

    assert_eq!(env.stored_state().await, before);
    let refusal = env.refusals().await.pop().unwrap();
    assert_eq!(refusal.payload["operation"], "creation.undo");
    assert_eq!(refusal.node, Some(file.id));

    env.lift(hold).await;
    env.world.clock.advance(8 * DAY);
    assert_eq!(run().await, GraphUndo::Revert);
    assert!(stored(&env.world, file.id).await.is_none());
}

/// P15 (R10): the blob of a version that is not held is shared with a held file's.
#[tokio::test]
async fn shredding_a_blob_a_kept_version_shares_changes_nothing() {
    let env = Env::new().await;
    let (_, free) = env.file(&env.root, "free.txt", b"same").await;
    let (kept, _) = env.file(&env.root, "held.txt", b"same").await;
    let hold = env.hold(kept.id).await;
    let admin = env.world.admin_ctx("keys");
    let shred = || {
        let target = ShredTarget::Blob { version: free };
        keys::shred(&env.world.services, &admin, target)
    };

    let refusal = env.refused("keys.shred_blob", shred()).await;
    assert_eq!(refusal.payload["version"], free.to_string());

    env.lift(hold).await;
    shred().await.unwrap();
}

/// P16: one hold on one file keeps every key, whether a user or the operator command asks.
#[tokio::test]
async fn shredding_the_tenant_under_a_hold_changes_no_key() {
    let env = Env::new().await;
    let (kept, _) = env.file(&env.root, "held.txt", b"held").await;
    let hold = env.hold(kept.id).await;
    let confirm = env.world.tenant();
    let target = ShredTarget::Tenant { confirm };
    let admin = env.world.admin_ctx("keys");

    let by_user = keys::shred(&env.world.services, &admin, target);
    env.refused("keys.shred_tenant", by_user).await;
    let manager = keys::KeyManager::from_services(&env.world.services);
    let operator = keys::operator();
    let by_operator = manager.shred(confirm, &operator, target);
    let refusal = env.refused("keys.shred_tenant", by_operator).await;
    assert_eq!(refusal.actor, Some(keys::operator()));

    env.lift(hold).await;
    let manager = keys::KeyManager::from_services(&env.world.services);
    manager.shred(confirm, &operator, target).await.unwrap();
}

/// Moving out of a held folder works, tells the mover nothing, and keeps the hold (R7).
#[tokio::test]
async fn a_hold_follows_a_move_out_and_not_one_within() {
    let env = Env::new().await;
    let kept = env.folder(&env.root, "held").await;
    let inside = env.folder(&kept, "inside").await;
    let out = env.folder(&env.root, "out").await;
    let (file, _) = env.file(&kept, "f.txt", b"f").await;
    let hold = env.hold(kept.id).await;

    env.move_to(file.id, inside.id).await;
    assert_eq!(env.derived(hold).await, vec![], "still below the folder");

    env.move_to(file.id, out.id).await;
    assert_eq!(env.derived(hold).await, vec![HoldTarget::File(file.id)]);
    env.refused("node.delete", env.delete(file.id)).await;
    env.refused("node.delete", env.delete(out.id)).await;
    let changed = env.world.uow.events_of(EventKind::LegalHoldChanged).await;
    assert_eq!(changed.len(), 1);
    assert!(changed[0].audited);
    assert_eq!(changed[0].actor, Some(SubjectId::new("alice")));
    assert_eq!(changed[0].payload["hold"], hold.to_string());
    let added = json!([{ "kind": "file", "id": file.id.to_string() }]);
    assert_eq!(changed[0].payload["added"], added);

    env.move_to(file.id, env.root.id).await;
    assert_eq!(env.derived(hold).await.len(), 1, "named already");
}

/// An item restored to the drive root, because its folder is in the trash, stays held.
#[tokio::test]
async fn a_hold_follows_a_restore_to_the_drive_root() {
    let env = Env::new().await;
    let kept = env.folder(&env.root, "held").await;
    let (file, _) = env.file(&kept, "f.txt", b"f").await;
    let (back, _) = env.file(&kept, "back.txt", b"back").await;
    let hold = env.hold(kept.id).await;
    let alice = env.world.ctx("alice");
    env.trash(back.id).await;
    restore_node(&env.world.services, &alice, back.id)
        .await
        .unwrap();
    assert_eq!(env.derived(hold).await, vec![], "restored where it was");

    env.trash(file.id).await;
    env.trash(kept.id).await;
    let restored = restore_node(&env.world.services, &alice, file.id)
        .await
        .unwrap();

    assert_eq!(restored.node.parent, Some(env.root.id));
    assert_eq!(env.derived(hold).await, vec![HoldTarget::File(file.id)]);
    env.refused("node.delete", env.delete(file.id)).await;
}

/// An item trashed on its own inside a folder is rescued to the drive root when the folder is
/// deleted. With the folder's hold lifted less than 7 days ago the delete passes; the rescued
/// item keeps the rest of the grace, so the purge leaves it.
#[tokio::test]
async fn a_hold_follows_a_nested_trash_item_to_the_drive_root() {
    let env = Env::new().await;
    let kept = env.folder(&env.root, "held").await;
    let (file, _) = env.file(&kept, "f.txt", b"f").await;
    let hold = env.hold(kept.id).await;
    env.trash(file.id).await;
    env.world.clock.advance(60 * DAY);
    env.refused("node.delete", env.delete(kept.id)).await;
    env.lift(hold).await;

    env.delete(kept.id).await.unwrap();

    assert_eq!(env.derived(hold).await, vec![HoldTarget::File(file.id)]);
    let rescued = stored(&env.world, file.id).await.unwrap();
    assert_eq!(rescued.parent, Some(env.root.id));
    env.purge().await;
    assert!(stored(&env.world, file.id).await.is_some());
    env.world.clock.advance(8 * DAY);
    env.purge().await;
    assert!(stored(&env.world, file.id).await.is_none());
}

/// Undoing a move out leaves the hold on the node too; undoing a move in keeps the hold of the
/// folder it entered.
#[tokio::test]
async fn a_hold_follows_the_undo_of_a_move() {
    let env = Env::new().await;
    let kept = env.folder(&env.root, "held").await;
    let free = env.folder(&env.root, "free").await;
    let (leaves, _) = env.file(&kept, "leaves.txt", b"1").await;
    let (enters, _) = env.file(&free, "enters.txt", b"2").await;
    let hold = env.hold(kept.id).await;
    for (node, to, expected) in [
        (&leaves, &free, vec![leaves.id]),
        (&enters, &kept, vec![leaves.id, enters.id]),
    ] {
        env.move_to(node.id, to.id).await;
        let undo = MoveBack {
            before: node.clone(),
            after: stored(&env.world, node.id).await.unwrap(),
            actor: SubjectId::new("alice"),
            at: node.updated_at,
        };
        let mut tx = env.world.uow.begin().await.unwrap();
        let outcome = undo.undo(tx.as_mut()).await.unwrap();
        tx.commit().await.unwrap();

        assert_eq!(outcome, GraphUndo::Revert);
        let back = stored(&env.world, node.id).await.unwrap();
        assert_eq!(back.parent, node.parent);
        let derived: Vec<NodeId> = env
            .derived(hold)
            .await
            .iter()
            .filter_map(HoldTarget::node)
            .collect();
        assert_eq!(derived, expected);
    }
}
