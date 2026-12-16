//! Trash and restore.

use rustdrive_domain::{
    Access, DomainError, EventKind, NewEvent, Node, NodeId, Scope, Timestamp, Trash,
};

use super::{NodeView, drive_root, free_name, lock_node, reload, view};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::tuples::{enqueue, reparent};
use crate::outbox::undo::Retrash;
use crate::ports::OutboxId;
use crate::retention::{DeletionLock, Mover, lock_deletions, restore_subtree};
use crate::uow::Tx;
use crate::usecases::{Services, access, locks};

/// Puts a node and its live subtree in the trash and records `file.trashed`. Needs write
/// access; a drive root cannot be trashed and a trashed node cannot be trashed again.
pub async fn trash_node(
    s: &Services,
    ctx: &RequestContext,
    id: NodeId,
) -> Result<NodeView, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, id, Access::Write).await?;
    let mut tx = s.uow.begin().await?;
    let mut node = lock_node(tx.as_mut(), ctx.tenant, id).await?;
    if node.is_root() {
        return Err(DomainError::DriveRoot.into());
    }
    if node.is_trashed() {
        return Err(DomainError::TrashState.into());
    }
    let at = s.clock.now();
    locks::ensure_detachable(tx.as_mut(), ctx, &node, at).await?;
    let trash = Trash {
        at,
        by: ctx.subject.clone(),
        root: id,
    };
    tx.tree().trash_subtree(ctx.tenant, id, &trash).await?;
    node.touch(at);
    tx.tree().update(&node).await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::FileTrashed,
        Some(ctx.subject.clone()),
    )
    .node(&node);
    tx.events().append(&event).await?;
    finish(tx, ctx, id).await
}

/// Takes a node the user trashed (with everything trashed together with it) out of the trash
/// and records `file.restored`.
///
/// It returns to its original parent, or to the drive root when that parent was deleted or is
/// itself in the trash (decision A13); a taken name gets a ` (n)` suffix. Needs write access.
/// Legal holds on the folders it leaves follow it to the root (retention R7).
/// A node that was trashed as part of a folder is restored by restoring that folder
/// (`conflict` otherwise). An item a delete in parts has started on (purging, phase 9, L16),
/// or holding a node trashed with it that one has started on, is refused with `conflict` too:
/// part of its subtree is already gone. It can be restored once that delete has finished.
pub async fn restore_node(
    s: &Services,
    ctx: &RequestContext,
    id: NodeId,
) -> Result<NodeView, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, id, Access::Write).await?;
    let mut tx = s.uow.begin().await?;
    let lock = lock_deletions(tx.as_mut(), ctx.tenant).await?;
    let node = lock_node(tx.as_mut(), ctx.tenant, id).await?;
    let trash = own_trash(&node)?;
    if tx.tree().purging_in_trash_item(ctx.tenant, id).await? {
        return Err(AppError::conflict(
            "this item, or an item inside it, is being deleted for good and cannot be restored",
        ));
    }
    let parent = restore_parent(tx.as_mut(), &node).await?;
    locks::ensure_writable(tx.as_mut(), ctx, parent.id, s.clock.now()).await?;
    let restored = put_back(tx.as_mut(), ctx, &lock, (&node, parent.id), s.clock.now()).await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::FileRestored,
        Some(ctx.subject.clone()),
    )
    .node(&restored)
    .field("parent", parent.id.to_string())
    .field("name", restored.name.as_str())
    .field("to_root", Some(parent.id) != node.parent);
    tx.events().append(&event).await?;
    let pending = enqueue_return(tx.as_mut(), node.parent, &restored).await?;
    let result = finish(tx, ctx, id).await?;
    let undo = Retrash {
        tenant: ctx.tenant,
        node: id,
        restored: restored.revision,
        trash,
        at: s.clock.now(),
    };
    s.relationships.deliver(ctx.tenant, &pending, &undo).await?;
    Ok(result)
}

/// Takes `node` out of the trash to `parent`, under its name or the next free one there, with
/// the legal holds it leaves; returns it as restored.
async fn put_back(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    lock: &DeletionLock,
    (node, parent): (&Node, NodeId),
    at: Timestamp,
) -> Result<Node, AppError> {
    let name = free_name(tx, ctx.tenant, parent, &node.name, node.kind).await?;
    let mover = Mover {
        by: Some(&ctx.subject),
        at,
    };
    restore_subtree(tx, lock, node, (parent, &name), mover).await?;
    let mut restored = reload(tx, ctx.tenant, node.id).await?;
    restored.touch(at);
    tx.tree().update(&restored).await?;
    Ok(restored)
}

/// Enqueues the `parent` relationship change of a node restored somewhere other than `old`.
async fn enqueue_return(
    tx: &mut dyn Tx,
    old: Option<NodeId>,
    restored: &Node,
) -> Result<Vec<OutboxId>, AppError> {
    match old {
        Some(old) if restored.parent != Some(old) => enqueue(tx, reparent(restored, old)?).await,
        _ => Ok(Vec::new()),
    }
}

/// The trash record of a node the user trashed itself: one trashed with its folder is restored
/// with that folder (`conflict`), and a live node cannot be restored.
fn own_trash(node: &Node) -> Result<Trash, AppError> {
    match &node.trash {
        Some(trash) if trash.root == node.id => Ok(trash.clone()),
        Some(_) => Err(AppError::conflict(
            "this item was trashed with its folder; restore that folder",
        )),
        None => Err(DomainError::TrashState.into()),
    }
}

/// The original parent if it is still a live folder, else the drive root.
async fn restore_parent(tx: &mut dyn Tx, node: &Node) -> Result<Node, AppError> {
    if let Some(parent) = node.parent
        && let Some(found) = tx.tree().get_for_update(node.tenant, parent).await?
        && !found.is_trashed()
    {
        return Ok(found);
    }
    let root = drive_root(tx, node.tenant, node.drive).await?;
    lock_node(tx, node.tenant, root).await
}

async fn finish(
    mut tx: Box<dyn Tx>,
    ctx: &RequestContext,
    id: NodeId,
) -> Result<NodeView, AppError> {
    let node = reload(tx.as_mut(), ctx.tenant, id).await?;
    let result = view(tx.as_mut(), ctx, node).await?;
    tx.commit().await?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::DriveRole;

    use super::super::testing::{file, folder, stored};
    use super::super::{UpdateNode, update_node};
    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;

    async fn trash(world: &FakeWorld, id: NodeId) -> NodeView {
        trash_node(&world.services, &world.ctx("alice"), id)
            .await
            .unwrap()
    }

    async fn restore(world: &FakeWorld, id: NodeId) -> Result<NodeView, AppError> {
        restore_node(&world.services, &world.ctx("alice"), id).await
    }

    #[tokio::test]
    async fn trash_and_restore_bring_back_the_subtree_with_unchanged_ids() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;
        let (f, _) = file(&world, &a, "f.pdf", 3).await;

        let trashed = trash(&world, a.id).await;
        assert!(trashed.node.is_trashed());
        assert_eq!(trashed.node.revision, a.revision + 1);
        let child = stored(&world, f.id).await.unwrap();
        assert_eq!(child.trash.unwrap().root, a.id);

        let restored = restore(&world, a.id).await.unwrap();

        assert_eq!(restored.node.parent, Some(root.id));
        assert_eq!(restored.node.name.as_str(), "a");
        assert!(!stored(&world, f.id).await.unwrap().is_trashed());
        assert_eq!(world.uow.events_of(EventKind::FileTrashed).await.len(), 1);
        let events = world.uow.events_of(EventKind::FileRestored).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["to_root"], false);
    }

    #[tokio::test]
    async fn restore_suffixes_a_taken_name() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let (report, _) = file(&world, &root, "Report.pdf", 1).await;
        trash(&world, report.id).await;
        file(&world, &root, "Report.pdf", 2).await;

        let restored = restore(&world, report.id).await.unwrap();

        assert_eq!(restored.node.name.as_str(), "Report (1).pdf");
    }

    #[tokio::test]
    async fn restore_goes_to_the_drive_root_when_the_parent_is_trashed() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let p = folder(&world, "alice", root.id, "p").await;
        let (f, _) = file(&world, &p, "f.pdf", 1).await;
        file(&world, &root, "f.pdf", 2).await;
        trash(&world, f.id).await;
        trash(&world, p.id).await;

        let restored = restore(&world, f.id).await.unwrap();

        assert_eq!(restored.node.parent, Some(root.id));
        assert_eq!(restored.node.depth, 1);
        assert_eq!(restored.node.name.as_str(), "f (1).pdf");
        let events = world.uow.events_of(EventKind::FileRestored).await;
        assert_eq!(events[0].payload["to_root"], true);
        assert!(stored(&world, p.id).await.unwrap().is_trashed());
    }

    #[tokio::test]
    async fn restore_goes_to_the_drive_root_when_the_parent_was_deleted() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let p = folder(&world, "alice", root.id, "p").await;
        let inner = folder(&world, "alice", p.id, "inner").await;
        let (f, _) = file(&world, &inner, "f.pdf", 1).await;
        trash(&world, inner.id).await;
        super::super::delete_node(&world.services, &world.ctx("alice"), p.id)
            .await
            .unwrap();
        assert!(stored(&world, p.id).await.is_none());
        let kept = stored(&world, inner.id).await.unwrap();
        assert!(kept.is_trashed(), "still in the trash");
        assert_eq!(kept.parent, Some(root.id));

        let restored = restore(&world, inner.id).await.unwrap();

        assert_eq!(restored.node.parent, Some(root.id));
        assert_eq!(restored.node.depth, 1);
        let child = stored(&world, f.id).await.unwrap();
        assert!(!child.is_trashed());
        assert_eq!(child.depth, 2);
    }

    #[tokio::test]
    async fn only_trash_roots_are_restored() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;
        let inner = folder(&world, "alice", a.id, "inner").await;

        let err = restore(&world, a.id).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict, "not in the trash");
        trash(&world, a.id).await;
        let err = restore(&world, inner.id).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict, "trashed with its folder");
    }

    #[tokio::test]
    async fn roots_and_trashed_nodes_cannot_be_trashed() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;
        let ctx = world.ctx("alice");

        let err = trash_node(&world.services, &ctx, root.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
        trash(&world, a.id).await;
        let err = trash_node(&world.services, &ctx, a.id).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict);
    }

    #[tokio::test]
    async fn trash_needs_write_access() {
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "olga").await;
        world.authz.grant_drive("rita", drive.id, Access::Read);
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        let a = folder(&world, "olga", root.id, "a").await;

        let err = trash_node(&world.services, &world.ctx("rita"), a.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        trash_node(&world.services, &world.ctx("bob"), a.id)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_trashed_name_is_free_for_a_new_sibling() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;
        trash(&world, a.id).await;
        let b = folder(&world, "alice", root.id, "b").await;
        let rename = UpdateNode {
            name: Some("a".into()),
            ..UpdateNode::new(b.id)
        };
        update_node(&world.services, &world.ctx("alice"), rename, |_| Ok(()))
            .await
            .unwrap();
    }
}
