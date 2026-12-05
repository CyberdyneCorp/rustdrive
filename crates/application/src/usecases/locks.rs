//! WebDAV locks as a precondition of every write (decision C14 of D-4a.6).
//!
//! Upload commit, rename and move, trash, permanent delete, version restore and `dav.props`
//! writes call [`ensure_writable`] inside their transaction, after locking the node: an
//! unexpired lock on the node, or a depth-infinity lock on an ancestor, held by another subject
//! is 423 `locked`. The lock owner passes here, on every interface; WebDAV clients must still
//! present the lock token, which the WebDAV lock system checks at the interface.

use rustdrive_domain::{NodeId, Timestamp};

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
    #[tokio::test]
    async fn write_use_cases_honor_another_users_lock() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let file = create(&world, &root, "a.txt", NodeKind::File).await.id;
        lock(&world, file, "bob", LockDepth::Zero, 60).await;
        let s = &world.services;
        let ctx = world.ctx("alice");
        let err = crate::usecases::tree::trash_node(s, &ctx, file)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Locked);
        let err = crate::usecases::tree::delete_node(s, &ctx, file)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Locked);
    }
}
