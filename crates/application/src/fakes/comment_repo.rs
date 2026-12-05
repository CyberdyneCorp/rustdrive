use std::cmp::Reverse;
use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{Comment, CommentId, NodeId, TenantId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::{CommentRepo, Thread};

#[derive(Debug, Clone, Default)]
pub struct CommentTable {
    /// Mentions are stored on each comment.
    pub comments: BTreeMap<(TenantId, NodeId, CommentId), Comment>,
}

impl CommentTable {
    fn of_node(&self, tenant: TenantId, node: NodeId) -> impl Iterator<Item = &Comment> {
        self.comments
            .values()
            .filter(move |c| c.tenant == tenant && c.node == node)
    }

    fn thread(&self, root: &Comment) -> Thread {
        let mut replies: Vec<Comment> = self
            .of_node(root.tenant, root.node)
            .filter(|c| c.thread == root.id && !c.is_root())
            .cloned()
            .collect();
        replies.sort_by_key(|c| (c.created_at, c.id));
        Thread {
            root: root.clone(),
            replies,
        }
    }
}

#[async_trait]
impl CommentRepo for FakeTx {
    async fn insert(&mut self, comment: &Comment) -> Result<(), AppError> {
        let table = &mut self.state().comments;
        // The thread's foreign key in Postgres (migration 0504) refuses a reply to a gone root.
        let root = (comment.tenant, comment.node, comment.thread);
        if !comment.is_root() && !table.comments.contains_key(&root) {
            return Err(AppError::conflict("the thread was deleted"));
        }
        let key = (comment.tenant, comment.node, comment.id);
        table.comments.insert(key, comment.clone());
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: CommentId,
    ) -> Result<Option<Comment>, AppError> {
        Ok(self
            .state()
            .comments
            .comments
            .get(&(tenant, node, id))
            .cloned())
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: CommentId,
    ) -> Result<Option<Comment>, AppError> {
        // The fake's state is behind one lock already; nothing else to hold.
        CommentRepo::get(self, tenant, node, id).await
    }

    async fn list_threads(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        resolved: Option<bool>,
        page: &PageRequest,
    ) -> Result<Page<Thread>, AppError> {
        let table = &self.state().comments;
        let mut roots: Vec<&Comment> = table
            .of_node(tenant, node)
            .filter(|c| c.is_root())
            .filter(|c| resolved.is_none_or(|r| r == c.resolution.is_some()))
            .collect();
        roots.sort_by_key(|c| Reverse((c.created_at, c.id)));
        let threads = roots.into_iter().map(|root| table.thread(root)).collect();
        Ok(paginate(threads, page))
    }

    async fn update(&mut self, comment: &Comment) -> Result<bool, AppError> {
        let key = (comment.tenant, comment.node, comment.id);
        let Some(stored) = self.state().comments.comments.get_mut(&key) else {
            return Ok(false);
        };
        stored.body.clone_from(&comment.body);
        stored.mentions.clone_from(&comment.mentions);
        stored.edited_at = comment.edited_at;
        stored.deleted_at = comment.deleted_at;
        stored.resolution.clone_from(&comment.resolution);
        Ok(true)
    }

    async fn delete(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: CommentId,
    ) -> Result<bool, AppError> {
        let key = (tenant, node, id);
        let table = &mut self.state().comments;
        // The replies' foreign keys in Postgres (migration 0504) refuse this delete the same way.
        if table
            .of_node(tenant, node)
            .any(|c| c.thread == id && c.id != id)
        {
            return Err(AppError::conflict("the thread still has replies"));
        }
        Ok(table.comments.remove(&key).is_some())
    }

    async fn reply_count(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        root: CommentId,
    ) -> Result<u32, AppError> {
        let count = self
            .state()
            .comments
            .of_node(tenant, node)
            .filter(|c| c.thread == root && c.id != root)
            .count();
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{CommentBody, Resolution, SubjectId};
    use uuid::Uuid;

    use super::*;
    use crate::fakes::FakeWorld;
    use crate::uow::UnitOfWork;

    fn comment(world: &FakeWorld, id: u128, thread: u128) -> Comment {
        let id_of = |n| CommentId::from_uuid(Uuid::from_u128(n));
        Comment {
            id: id_of(id),
            tenant: world.tenant(),
            node: NodeId::from_uuid(Uuid::from_u128(1)),
            thread: id_of(thread),
            parent: (id != thread).then(|| id_of(thread)),
            author: SubjectId::new("alice"),
            body: Some(CommentBody::parse(format!("comment {id}")).unwrap()),
            anchor: None,
            mentions: vec![SubjectId::new("bob")],
            created_at: time::OffsetDateTime::UNIX_EPOCH
                + time::Duration::seconds(i64::try_from(id).unwrap()),
            edited_at: None,
            deleted_at: None,
            resolution: None,
        }
    }

    #[tokio::test]
    async fn threads_list_newest_root_first_with_their_replies() {
        let world = FakeWorld::new();
        let t = world.tenant();
        let mut tx = world.uow.begin().await.unwrap();
        let repo = tx.comments();
        for (id, thread) in [(1, 1), (2, 1), (3, 3), (4, 1)] {
            repo.insert(&comment(&world, id, thread)).await.unwrap();
        }
        let node = comment(&world, 1, 1).node;
        let all = PageRequest::first(10);
        let page = repo.list_threads(t, node, None, &all).await.unwrap();
        let shape: Vec<(u128, Vec<u128>)> = page
            .items
            .iter()
            .map(|th| {
                let replies = th.replies.iter().map(|r| r.id.as_uuid().as_u128());
                (th.root.id.as_uuid().as_u128(), replies.collect())
            })
            .collect();
        assert_eq!(shape, [(3, vec![]), (1, vec![2, 4])]);
        assert_eq!(
            repo.reply_count(t, node, comment(&world, 1, 1).id)
                .await
                .unwrap(),
            2
        );

        let resolved = Comment {
            resolution: Some(Resolution {
                by: SubjectId::new("bob"),
                at: time::OffsetDateTime::UNIX_EPOCH,
            }),
            ..comment(&world, 3, 3)
        };
        assert!(repo.update(&resolved).await.unwrap());
        let open = repo.list_threads(t, node, Some(false), &all).await.unwrap();
        assert_eq!(open.items.len(), 1);
        assert_eq!(open.items[0].root.id, comment(&world, 1, 1).id);

        let deleted_root = Comment {
            body: None,
            deleted_at: Some(time::OffsetDateTime::UNIX_EPOCH),
            ..comment(&world, 1, 1)
        };
        assert!(repo.update(&deleted_root).await.unwrap());
        let stored = repo.get(t, node, deleted_root.id).await.unwrap().unwrap();
        assert_eq!(stored.body, None);
        assert!(
            repo.delete(t, node, comment(&world, 2, 1).id)
                .await
                .unwrap()
        );
        assert_eq!(repo.reply_count(t, node, deleted_root.id).await.unwrap(), 1);
    }

    /// A root whose reply count went stale (a reply arrived after it was read) is not deleted:
    /// the delete fails and the reply stays, as the foreign keys of migration 0504 enforce.
    #[tokio::test]
    async fn a_root_with_replies_is_never_deleted() {
        let world = FakeWorld::new();
        let t = world.tenant();
        let mut tx = world.uow.begin().await.unwrap();
        let repo = tx.comments();
        let (root, reply) = (comment(&world, 1, 1), comment(&world, 2, 1));
        repo.insert(&root).await.unwrap();
        repo.insert(&reply).await.unwrap();

        let err = repo.delete(t, root.node, root.id).await.unwrap_err();
        assert_eq!(err.code(), crate::error::ErrorCode::Conflict);
        assert!(repo.get(t, root.node, root.id).await.unwrap().is_some());
        assert!(repo.get(t, root.node, reply.id).await.unwrap().is_some());

        assert!(repo.delete(t, root.node, reply.id).await.unwrap());
        assert!(repo.delete(t, root.node, root.id).await.unwrap());
        assert_eq!(repo.reply_count(t, root.node, root.id).await.unwrap(), 0);
    }
}
