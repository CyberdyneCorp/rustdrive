//! Permanent delete and emptying the trash. Both need manage access: the owner of a personal
//! drive or an organizer of a shared drive (a member who can read gets 403, decision A15).

use rustdrive_domain::{Access, DomainError, DriveId, EventKind, NewEvent, NodeId, Scope};

use super::{Listing, list_all, lock_node, remove_subtree};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access, locks};

/// Deletes a node, its subtree, their versions and stars for good, releases their blob
/// references, and records `file.deleted` (audited). The node may be live or trashed. Items
/// under it that were trashed on their own stay in the trash, moved to the drive root.
pub async fn delete_node(s: &Services, ctx: &RequestContext, id: NodeId) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, id, Access::Manage).await?;
    let mut tx = s.uow.begin().await?;
    let node = lock_node(tx.as_mut(), ctx.tenant, id).await?;
    if node.is_root() {
        return Err(DomainError::DriveRoot.into());
    }
    locks::ensure_detachable(tx.as_mut(), ctx, &node, s.clock.now()).await?;
    let removed = remove_subtree(tx.as_mut(), ctx.tenant, id).await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::FileDeleted,
        Some(ctx.subject.clone()),
    )
    .node(&node)
    .field("name", node.name.as_str())
    .field("nodes", removed);
    tx.events().append(&event).await?;
    tx.commit().await
}

/// Deletes everything in `drive`'s trash for good and records one `trash.emptied` (audited)
/// with the number of items and nodes. Returns how many items (trash roots) were deleted.
/// An item trashed before its folder is deleted on its own, not with the folder, so each
/// listed item is deleted exactly once.
pub async fn empty_trash(
    s: &Services,
    ctx: &RequestContext,
    drive: DriveId,
) -> Result<usize, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_drive(s, ctx, drive, Access::Manage).await?;
    let mut tx = s.uow.begin().await?;
    let roots = list_all(tx.as_mut(), ctx.tenant, Listing::Trash(drive)).await?;
    let mut nodes = 0;
    for root in &roots {
        nodes += remove_subtree(tx.as_mut(), ctx.tenant, root.id).await?;
    }
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::TrashEmptied,
        Some(ctx.subject.clone()),
    )
    .drive(drive)
    .field("items", roots.len())
    .field("nodes", nodes);
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(roots.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::DriveRole;

    use super::super::testing::{file, folder, refcount, stored};
    use super::super::{UpdateNode, copy_node, trash_node, update_node};
    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;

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

        assert_eq!(items, 2);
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

        assert_eq!(items, 2);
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
}
