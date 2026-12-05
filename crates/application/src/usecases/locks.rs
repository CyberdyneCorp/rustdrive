//! WebDAV locks as a precondition of every write (decision C14 of D-4a.6).
//!
//! The write use cases call these checks inside their transaction, after locking the node. A
//! lock held by someone other than the caller blocks:
//!
//! - writing a node's content, properties or versions ([`ensure_writable`]: upload of a new
//!   version, version restore, `dav.props`, description edits): an unexpired lock on the node,
//!   or a depth-infinity lock on an ancestor;
//! - adding a member to a folder or removing one ([`ensure_writable`] on the folder: new file
//!   or folder, copy into it, the destination of a move, a restore from the trash): RFC 4918
//!   section 7 makes a folder's membership part of its locked state;
//! - renaming, moving, trashing or deleting a node ([`ensure_detachable`]): the node, the
//!   folder it leaves, and any lock inside its subtree, whatever its depth (RFC 4918 sections
//!   9.6 and 9.9). Without the subtree check a permanent delete would drop a lock someone
//!   holds through the `dav_locks` cascade.
//!
//! Each is 423 `locked`. The lock owner passes here, on every interface; WebDAV clients must
//! still present the lock token, which the WebDAV lock system checks at the interface.

use rustdrive_domain::{Node, NodeId, Timestamp};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::uow::Tx;

/// Fails with `locked` when a lock held by someone other than the caller covers `node` at
/// `at`.
pub async fn ensure_writable(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    node: NodeId,
    at: Timestamp,
) -> Result<(), AppError> {
    let locks = tx.dav_locks().covering(ctx.tenant, node, at).await?;
    if locks
        .iter()
        .any(|lock| lock.blocks(&ctx.subject, lock.node == node, at))
    {
        return Err(AppError::locked());
    }
    Ok(())
}

/// Fails with `locked` unless the caller may take `node` out of where it is (rename, move,
/// trash, delete): the node and its folder are writable and no one else holds a lock inside
/// its subtree.
pub async fn ensure_detachable(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    node: &Node,
    at: Timestamp,
) -> Result<(), AppError> {
    ensure_writable(tx, ctx, node.id, at).await?;
    if let Some(parent) = node.parent {
        ensure_writable(tx, ctx, parent, at).await?;
    }
    let inside = tx.dav_locks().inside(ctx.tenant, node.id, at).await?;
    if inside
        .iter()
        .any(|lock| lock.blocks(&ctx.subject, true, at))
    {
        return Err(AppError::locked());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{
        DavLock, LockDepth, LockScope, LockToken, NewNode, Node, NodeKind, NodeName, SubjectId,
    };
    use time::Duration;

    use super::*;
    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;
    use crate::ports::{Clock, IdGen};
    use crate::uow::UnitOfWork;

    async fn create(world: &FakeWorld, parent: &Node, name: &str, kind: NodeKind) -> Node {
        let new = NewNode {
            id: NodeId::from_uuid(world.ids.next()),
            kind,
            name: NodeName::parse(name).unwrap(),
            created_by: SubjectId::new("alice"),
            at: world.clock.now(),
        };
        let node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
        let mut tx = world.uow.begin().await.unwrap();
        tx.tree().insert(&node).await.unwrap();
        tx.commit().await.unwrap();
        node
    }

    async fn lock(world: &FakeWorld, node: NodeId, owner: &str, depth: LockDepth, ttl: i64) {
        let lock = DavLock {
            tenant: world.tenant(),
            token: LockToken::new(world.ids.next()),
            node,
            owner: SubjectId::new(owner),
            owner_info: None,
            scope: LockScope::Exclusive,
            depth,
            expires_at: world.clock.now() + Duration::seconds(ttl),
        };
        let mut tx = world.uow.begin().await.unwrap();
        tx.dav_locks().insert(&lock).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn check(world: &FakeWorld, who: &str, node: NodeId) -> Result<(), AppError> {
        let mut tx = world.uow.begin().await.unwrap();
        ensure_writable(tx.as_mut(), &world.ctx(who), node, world.clock.now()).await
    }

    #[tokio::test]
    async fn another_users_lock_on_the_node_is_423_and_the_owner_passes() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let file = create(&world, &root, "a.txt", NodeKind::File).await.id;
        assert!(check(&world, "bob", file).await.is_ok(), "unlocked");
        lock(&world, file, "alice", LockDepth::Zero, 60).await;
        let err = check(&world, "bob", file).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Locked);
        assert!(check(&world, "alice", file).await.is_ok(), "the owner");
    }

    #[tokio::test]
    async fn only_depth_infinity_locks_reach_below_and_expired_locks_nothing() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let folder = create(&world, &root, "f", NodeKind::Folder).await;
        let file = create(&world, &folder, "a.txt", NodeKind::File).await.id;
        lock(&world, folder.id, "alice", LockDepth::Zero, 60).await;
        assert!(check(&world, "bob", file).await.is_ok(), "depth 0");
        lock(&world, root.id, "alice", LockDepth::Infinity, 0).await;
        assert!(check(&world, "bob", file).await.is_ok(), "expired");
        lock(&world, root.id, "alice", LockDepth::Infinity, 60).await;
        let err = check(&world, "bob", file).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Locked);
    }
}

#[cfg(test)]
mod use_case_tests;
