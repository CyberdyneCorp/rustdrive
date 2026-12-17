//! Permanent delete and emptying the trash. Both need manage access: the owner of a personal
//! drive or an organizer of a shared drive (a member who can read gets 403, decision A15).
//!
//! Both delete in bounded parts, one transaction each (phase 9, L16; see [`super::parts`]), and
//! neither deletes what a legal hold or a minimum retention keeps (retention R5, R8).

use rustdrive_domain::{Access, DomainError, DriveId, EventKind, NewEvent, NodeId, Scope};

use super::parts::Deleter;
use super::{Listing, list_all, lock_node};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::retention::{Refusal, RefusedOperation, lock_deletions, recorded};
use crate::usecases::{Services, access, locks};

/// Deletes a node, its subtree, their versions and stars for good, releases their blob
/// references, and records `file.deleted` (audited). The node may be live or trashed. Items
/// under it that were trashed on their own stay in the trash, moved to the drive root.
///
/// A subtree larger than `delete_part_nodes` is deleted in parts, each with its own
/// `file.deleted` (`partial` until the last); the first such part moves what is left to the
/// trash, marked purging, so a stop between two parts leaves it there for the trash purge to
/// finish, and it can no longer be restored. A node trashed with its folder stays where it
/// is; the folder cannot be restored until the node is gone.
///
/// Fails with `retained`, deleting nothing, when anything in the subtree is kept (R5), and
/// records an audited `retention.refused`. A hold placed between two parts stops the delete
/// there the same way: what is left stays, marked purging.
pub async fn delete_node(s: &Services, ctx: &RequestContext, id: NodeId) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, id, Access::Manage).await?;
    let refusal = Refusal::new(ctx.tenant, Some(&ctx.subject), RefusedOperation::DeleteNode)
        .on(|e| e.node_id(id));
    recorded(s.uow.as_ref(), refusal, delete_authorized(s, ctx, id).await).await
}

async fn delete_authorized(s: &Services, ctx: &RequestContext, id: NodeId) -> Result<(), AppError> {
    let deleter = user_deleter(s, ctx, None);
    let mut tx = s.uow.begin().await?;
    let lock = lock_deletions(tx.as_mut(), ctx.tenant).await?;
    let node = lock_node(tx.as_mut(), ctx.tenant, id).await?;
    if node.is_root() {
        return Err(DomainError::DriveRoot.into());
    }
    locks::ensure_detachable(tx.as_mut(), ctx, &node, s.clock.now()).await?;
    // A node trashed with its folder: a restore of that folder, which locks it first, waits
    // for this part, then sees the node purging and is refused.
    if let Some(trash) = node.trash.as_ref().filter(|t| t.root != id) {
        lock_node(tx.as_mut(), ctx.tenant, trash.root).await?;
    }
    let part = deleter.commit_part(tx, &lock, &node).await?;
    if !part.done {
        deleter.finish(s.uow.as_ref(), ctx.tenant, id).await?;
    }
    Ok(())
}

/// What emptying a trash did with its items (trash roots).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EmptiedTrash {
    /// Items deleted.
    pub items: usize,
    /// Items left because something in them is kept by a hold or a minimum retention.
    pub kept: usize,
}

/// Deletes everything in `drive`'s trash for good, one trashed item per transaction (a large
/// one in parts), each with its audited `file.deleted` (`reason: trash_emptied`), then records
/// one `trash.emptied` (audited) with the number of items and nodes. An item trashed before its folder is deleted on its own, not
/// with the folder, so each listed item is deleted exactly once; an item restored meanwhile is
/// skipped.
///
/// An item in which anything is kept by a hold or a minimum retention stays (R8) and is counted
/// in [`EmptiedTrash::kept`]; an audited `retention.refused`, hidden from the feed, records how
/// many did. `trash.emptied` does not say it: every reader of the drive sees that one.
pub async fn empty_trash(
    s: &Services,
    ctx: &RequestContext,
    drive: DriveId,
) -> Result<EmptiedTrash, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_drive(s, ctx, drive, Access::Manage).await?;
    let mut tx = s.uow.begin().await?;
    let roots = list_all(tx.as_mut(), ctx.tenant, Listing::Trash(drive)).await?;
    tx.rollback().await?;
    let deleter = user_deleter(s, ctx, Some("trash_emptied"));
    let (mut emptied, mut nodes) = (EmptiedTrash::default(), 0);
    for root in &roots {
        let removed = deleter
            .delete_trash_root(s.uow.as_ref(), ctx.tenant, root.id)
            .await;
        match removed {
            Ok(Some(removed)) => {
                emptied.items += 1;
                nodes += removed;
            }
            Ok(None) => {}
            Err(err) if err.code() == ErrorCode::Retained => emptied.kept += 1,
            Err(err) => return Err(err),
        }
    }
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::TrashEmptied,
        Some(ctx.subject.clone()),
    )
    .drive(drive)
    .field("items", emptied.items)
    .field("nodes", nodes);
    let mut tx = s.uow.begin().await?;
    tx.events().append(&event).await?;
    if emptied.kept > 0 {
        let actor = Some(&ctx.subject);
        let refusal = Refusal::new(ctx.tenant, actor, RefusedOperation::EmptyTrash)
            .on(|e| e.drive(drive).field("kept", emptied.kept));
        refusal.append(tx.as_mut()).await?;
    }
    tx.commit().await?;
    Ok(emptied)
}

fn user_deleter(s: &Services, ctx: &RequestContext, reason: Option<&'static str>) -> Deleter {
    Deleter {
        actor: Some(ctx.subject.clone()),
        levels: s.settings.quotas.levels.clone(),
        reason,
        limit: s.settings.delete_part_nodes,
        now: s.clock.now(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::DriveRole;

    use super::super::testing::{
        assert_consistent, big_folder, file, folder, node_count, refcount, stored,
    };
    use super::super::{UpdateNode, copy_node, restore_node, trash_node, update_node};
    use crate::ports::page::PageRequest;

    /// A world whose deletes remove two nodes per transaction.
    fn small_parts() -> FakeWorld {
        let mut world = FakeWorld::new();
        world.services.settings.delete_part_nodes = 2;
        world
    }

    /// The trash roots `drive`'s trash lists.
    async fn trash_of(world: &FakeWorld, drive: DriveId) -> Vec<NodeId> {
        let page = PageRequest::first(50);
        let ctx = world.ctx("alice");
        let trash = super::super::list_trash(&world.services, &ctx, drive, &page)
            .await
            .unwrap();
        trash.items.iter().map(|v| v.node.id).collect()
    }
    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;
    use crate::uow::UnitOfWork;

    #[tokio::test]
    async fn delete_removes_the_subtree_its_versions_and_stars_and_releases_blobs() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let a = folder(&world, "alice", root.id, "a").await;
        let (f, blob) = file(&world, &a, "f.pdf", 9).await;
        let copy = super::super::CopyNode {
            source: f.id,
            parent: Some(root.id),
            name: None,
        };
        copy_node(&world.services, &ctx, copy).await.unwrap();
        let star = UpdateNode {
            starred: Some(true),
            ..UpdateNode::new(f.id)
        };
        update_node(&world.services, &ctx, star, |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(refcount(&world, blob).await, 2);

        delete_node(&world.services, &ctx, a.id).await.unwrap();

        assert!(stored(&world, a.id).await.is_none());
        assert!(stored(&world, f.id).await.is_none());
        let state = world.uow.state().await;
        assert!(state.versions.versions.values().all(|v| v.node != f.id));
        assert!(state.stars.stars.is_empty());
        assert_eq!(
            refcount(&world, blob).await,
            1,
            "the copy keeps its reference"
        );
        let events = world.uow.events_of(EventKind::FileDeleted).await;
        assert_eq!(events.len(), 1);
        assert!(events[0].audited);
        assert_eq!(events[0].payload["nodes"], 2);
    }

    #[tokio::test]
    async fn a_member_who_is_not_an_organizer_gets_403_and_the_file_stays() {
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "olga").await;
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        let (f, _) = file(&world, &root, "f.pdf", 1).await;

        let err = delete_node(&world.services, &world.ctx("bob"), f.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        assert!(stored(&world, f.id).await.is_some());
        let err = empty_trash(&world.services, &world.ctx("bob"), drive.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);

        delete_node(&world.services, &world.ctx("olga"), f.id)
            .await
            .unwrap();
        assert!(stored(&world, f.id).await.is_none());
    }

    #[tokio::test]
    async fn the_drive_root_cannot_be_deleted_and_strangers_get_404() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let err = delete_node(&world.services, &world.ctx("alice"), root.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
        let err = delete_node(&world.services, &world.ctx("bob"), root.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn emptying_the_trash_deletes_every_trashed_item_and_nothing_else() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let a = folder(&world, "alice", root.id, "a").await;
        let (f, blob) = file(&world, &a, "f.pdf", 1).await;
        let (g, _) = file(&world, &root, "g.pdf", 1).await;
        let keep = folder(&world, "alice", root.id, "keep").await;
        trash_node(&world.services, &ctx, a.id).await.unwrap();
        trash_node(&world.services, &ctx, g.id).await.unwrap();

        let items = empty_trash(&world.services, &ctx, drive.id).await.unwrap();

        assert_eq!(items, EmptiedTrash { items: 2, kept: 0 });
        for gone in [a.id, f.id, g.id] {
            assert!(stored(&world, gone).await.is_none());
        }
        assert!(stored(&world, keep.id).await.is_some());
        assert_eq!(refcount(&world, blob).await, 0);
        let events = world.uow.events_of(EventKind::TrashEmptied).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["items"], 2);
        assert_eq!(events[0].payload["nodes"], 3);
        assert_eq!(events[0].drive, Some(drive.id));
    }

    #[tokio::test]
    async fn emptying_the_trash_with_an_item_trashed_before_its_folder_deletes_both() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let p = folder(&world, "alice", root.id, "p").await;
        let (x, blob) = file(&world, &p, "x.pdf", 1).await;
        trash_node(&world.services, &ctx, x.id).await.unwrap();
        trash_node(&world.services, &ctx, p.id).await.unwrap();

        let items = empty_trash(&world.services, &ctx, drive.id).await.unwrap();

        assert_eq!(items, EmptiedTrash { items: 2, kept: 0 });
        assert!(stored(&world, p.id).await.is_none());
        assert!(stored(&world, x.id).await.is_none());
        assert_eq!(refcount(&world, blob).await, 0);
        let events = world.uow.events_of(EventKind::TrashEmptied).await;
        assert_eq!(events[0].payload["items"], 2);
        assert_eq!(events[0].payload["nodes"], 2);
    }

    #[tokio::test]
    async fn deleting_a_folder_keeps_an_item_trashed_on_its_own_in_the_trash() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let p = folder(&world, "alice", root.id, "p").await;
        let (x, blob) = file(&world, &p, "x.pdf", 1).await;
        trash_node(&world.services, &ctx, x.id).await.unwrap();

        delete_node(&world.services, &ctx, p.id).await.unwrap();

        let kept = stored(&world, x.id).await.unwrap();
        assert_eq!(kept.parent, Some(root.id));
        assert_eq!(kept.trash.map(|t| t.root), Some(x.id));
        assert_eq!(refcount(&world, blob).await, 1);
        let events = world.uow.events_of(EventKind::FileDeleted).await;
        assert_eq!(events[0].payload["nodes"], 1);
        let page = crate::ports::page::PageRequest::first(10);
        let trash = super::super::list_trash(&world.services, &ctx, drive.id, &page)
            .await
            .unwrap();
        let listed: Vec<NodeId> = trash.items.iter().map(|v| v.node.id).collect();
        assert_eq!(listed, vec![x.id], "still listed in the trash");
    }

    /// Phase 9 (L16, task 8.5): a live folder of nine nodes, two per transaction, goes in five
    /// parts, each with an audited `file.deleted` by the caller; an item trashed on its own
    /// inside it is moved to the drive root by the first part and stays in the trash.
    #[tokio::test]
    async fn deleting_a_large_folder_runs_in_parts_each_audited() {
        let world = small_parts();
        let (drive, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let (big, blobs) = big_folder(&world, root.id).await;
        let (x, kept_blob) = file(&world, &big, "x.pdf", 1).await;
        trash_node(&world.services, &ctx, x.id).await.unwrap();
        let before = node_count(&world).await;

        delete_node(&world.services, &ctx, big.id).await.unwrap();

        assert_eq!(node_count(&world).await, before - 9);
        assert!(stored(&world, big.id).await.is_none());
        for blob in blobs {
            assert_eq!(refcount(&world, blob).await, 0);
        }
        assert_eq!(refcount(&world, kept_blob).await, 1);
        assert_eq!(stored(&world, x.id).await.unwrap().parent, Some(root.id));
        assert_eq!(trash_of(&world, drive.id).await, vec![x.id]);
        assert_consistent(&world, before).await;
        let events = world.uow.events_of(EventKind::FileDeleted).await;
        assert_eq!(events.len(), 5);
        let partial: Vec<bool> = events
            .iter()
            .map(|e| e.payload.contains_key("partial"))
            .collect();
        assert_eq!(partial, vec![true, true, true, true, false]);
        let nodes: u64 = events
            .iter()
            .map(|e| e.payload["nodes"].as_u64().unwrap())
            .sum();
        assert_eq!(nodes, 9);
        for event in &events {
            assert_eq!(event.node, Some(big.id));
            assert_eq!(event.actor, Some(ctx.subject.clone()));
            assert!(event.audited);
        }
    }

    /// A delete that stops after any of its parts leaves a consistent tree; what is left is in
    /// the trash, cannot be restored, and deleting it again finishes it.
    #[tokio::test]
    async fn a_delete_stopped_after_any_part_is_consistent_and_a_retry_finishes_it() {
        for committed in 1..5 {
            let world = small_parts();
            let (drive, root) = world.personal_drive("alice").await;
            let ctx = world.ctx("alice");
            let (big, blobs) = big_folder(&world, root.id).await;
            let before = node_count(&world).await;
            world.uow.fail_commit_number(committed + 1);

            let err = delete_node(&world.services, &ctx, big.id)
                .await
                .unwrap_err();

            assert_eq!(err.code(), ErrorCode::Unavailable);
            assert_eq!(node_count(&world).await, before - 2 * committed);
            assert_consistent(&world, before).await;
            let left = stored(&world, big.id).await.unwrap();
            assert!(left.revision > big.revision, "trashed and touched");
            assert_eq!(left.trash.map(|t| t.root), Some(big.id), "{committed}");
            assert_eq!(trash_of(&world, drive.id).await, vec![big.id]);
            let refused = restore_node(&world.services, &ctx, big.id).await;
            assert_eq!(refused.unwrap_err().code(), ErrorCode::Conflict);

            delete_node(&world.services, &ctx, big.id).await.unwrap();

            assert_eq!(node_count(&world).await, before - 9);
            assert_consistent(&world, before).await;
            for blob in &blobs {
                assert_eq!(refcount(&world, *blob).await, 0);
            }
            assert_eq!(trash_of(&world, drive.id).await, Vec::<NodeId>::new());
        }
    }

    /// Emptying deletes one item per transaction (a large one in parts), each with an audited
    /// `file.deleted` (`reason: trash_emptied`), then records `trash.emptied`.
    #[tokio::test]
    async fn emptying_the_trash_deletes_item_by_item_each_audited() {
        let world = small_parts();
        let (drive, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let (big, _) = big_folder(&world, root.id).await;
        let (g, _) = file(&world, &root, "g.pdf", 1).await;
        trash_node(&world.services, &ctx, big.id).await.unwrap();
        trash_node(&world.services, &ctx, g.id).await.unwrap();
        let before = node_count(&world).await;

        let items = empty_trash(&world.services, &ctx, drive.id).await.unwrap();

        assert_eq!(items, EmptiedTrash { items: 2, kept: 0 });
        assert_eq!(node_count(&world).await, before - 10);
        assert_consistent(&world, before).await;
        let deleted = world.uow.events_of(EventKind::FileDeleted).await;
        assert_eq!(deleted.len(), 6, "one for g, five parts for big");
        assert!(
            deleted
                .iter()
                .all(|e| e.payload["reason"] == "trash_emptied")
        );
        assert!(deleted.iter().all(|e| e.audited));
        let emptied = world.uow.events_of(EventKind::TrashEmptied).await;
        assert_eq!(emptied.len(), 1);
        assert_eq!(emptied[0].payload["items"], 2);
        assert_eq!(emptied[0].payload["nodes"], 10);
    }

    /// An empty-trash stopped between two items keeps the items it did not reach (and a
    /// partly deleted one) in the trash; emptying again finishes.
    #[tokio::test]
    async fn an_empty_trash_stopped_midway_is_finished_by_emptying_again() {
        let world = small_parts();
        let (drive, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let (g, _) = file(&world, &root, "g.pdf", 1).await;
        let (big, _) = big_folder(&world, root.id).await;
        trash_node(&world.services, &ctx, g.id).await.unwrap();
        world.clock.advance(std::time::Duration::from_secs(1));
        trash_node(&world.services, &ctx, big.id).await.unwrap();
        let before = node_count(&world).await;
        // Newest first: big's first two parts commit, the third fails.
        world.uow.fail_commit_number(3);

        let err = empty_trash(&world.services, &ctx, drive.id)
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::Unavailable);
        assert_consistent(&world, before).await;
        assert_eq!(trash_of(&world, drive.id).await, vec![big.id, g.id]);
        let emptied = world.uow.events_of(EventKind::TrashEmptied).await;
        assert_eq!(emptied.len(), 0, "no summary before the last item");

        let items = empty_trash(&world.services, &ctx, drive.id).await.unwrap();

        assert_eq!(items, EmptiedTrash { items: 2, kept: 0 });
        assert_eq!(trash_of(&world, drive.id).await, Vec::<NodeId>::new());
        assert_eq!(node_count(&world).await, before - 10);
        assert_consistent(&world, before).await;
    }

    /// A trashed item restored before emptying reaches it is skipped, not deleted.
    #[tokio::test]
    async fn emptying_skips_an_item_restored_meanwhile() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let a = folder(&world, "alice", root.id, "a").await;
        trash_node(&world.services, &ctx, a.id).await.unwrap();
        let deleter = user_deleter(&world.services, &ctx, None);
        restore_node(&world.services, &ctx, a.id).await.unwrap();

        let removed = deleter
            .delete_trash_root(world.uow.as_ref(), world.tenant(), a.id)
            .await
            .unwrap();

        assert_eq!(removed, None);
        assert!(stored(&world, a.id).await.is_some());
        assert_eq!(trash_of(&world, drive.id).await, Vec::<NodeId>::new());
    }

    /// Regression (review of task 8.5): a large node trashed with its folder, deleted on its
    /// own, was marked purging without being a trash root: the delete answered 204 with the
    /// node half deleted, and restoring the folder brought the rest back. Now the node stays
    /// in its folder's trash item, purging, the folder cannot be restored until the delete
    /// finishes, and a retry finishes it.
    #[tokio::test]
    async fn deleting_a_large_node_trashed_with_its_folder_blocks_the_folder_restore_until_done() {
        let world = small_parts();
        let (drive, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let p = folder(&world, "alice", root.id, "p").await;
        let (keep, _) = file(&world, &p, "keep.pdf", 1).await;
        let (x, blobs) = big_folder(&world, p.id).await;
        trash_node(&world.services, &ctx, p.id).await.unwrap();
        let before = node_count(&world).await;
        world.uow.fail_commit_number(2);

        let err = delete_node(&world.services, &ctx, x.id).await.unwrap_err();

        assert_eq!(err.code(), ErrorCode::Unavailable);
        assert_eq!(node_count(&world).await, before - 2);
        assert_consistent(&world, before).await;
        let left = stored(&world, x.id).await.unwrap();
        assert_eq!(left.trash.map(|t| t.root), Some(p.id), "still in p's item");
        assert!(world.uow.state().await.tree.purging.contains(&x.id));
        assert_eq!(trash_of(&world, drive.id).await, vec![p.id]);
        let refused = restore_node(&world.services, &ctx, p.id).await;
        assert_eq!(refused.unwrap_err().code(), ErrorCode::Conflict);

        delete_node(&world.services, &ctx, x.id).await.unwrap();

        assert!(stored(&world, x.id).await.is_none());
        assert_eq!(node_count(&world).await, before - 9);
        assert_consistent(&world, before).await;
        for blob in blobs {
            assert_eq!(refcount(&world, blob).await, 0);
        }
        restore_node(&world.services, &ctx, p.id).await.unwrap();
        assert!(stored(&world, keep.id).await.unwrap().trash.is_none());
        assert!(world.uow.state().await.tree.purging.is_empty());
        trash_node(&world.services, &ctx, p.id).await.unwrap();
        assert_eq!(trash_of(&world, drive.id).await, vec![p.id]);
    }

    /// Only a trashed node can be marked purging, so a live node never carries the mark.
    #[tokio::test]
    async fn a_live_node_cannot_be_marked_purging() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;
        let mut tx = world.uow.begin().await.unwrap();

        let err = tx
            .tree()
            .mark_purging(world.tenant(), a.id)
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::Internal);
    }
}
