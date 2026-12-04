//! Read a node, list a folder's children, and list a drive's trash.

use rustdrive_domain::{Access, DomainError, DriveId, NodeId, Scope};

use super::{NodeView, reload, view, with_stars};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::tree_repo::ChildQuery;
use crate::usecases::{Services, access};

/// The node with the caller's star; `not_found` unless the caller can read it.
pub async fn get_node(
    s: &Services,
    ctx: &RequestContext,
    id: NodeId,
) -> Result<NodeView, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, id, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    let node = reload(tx.as_mut(), ctx.tenant, id).await?;
    view(tx.as_mut(), ctx, node).await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListChildren {
    pub parent: NodeId,
    pub query: ChildQuery,
    pub page: PageRequest,
}

/// One page of a folder's children (live ones, or trashed ones with `query.trashed`), in the
/// requested order. `invalid_request` when the parent is not a folder.
pub async fn list_children(
    s: &Services,
    ctx: &RequestContext,
    cmd: ListChildren,
) -> Result<Page<NodeView>, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, cmd.parent, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    let parent = reload(tx.as_mut(), ctx.tenant, cmd.parent).await?;
    if !parent.is_folder() {
        return Err(DomainError::NotAFolder(parent.id).into());
    }
    let page = tx
        .tree()
        .list_children(ctx.tenant, parent.id, &cmd.query, &cmd.page)
        .await?;
    with_page_stars(tx.as_mut(), ctx, page).await
}

/// One page of what was trashed in `drive` (the nodes the users trashed, not their
/// descendants), newest first.
pub async fn list_trash(
    s: &Services,
    ctx: &RequestContext,
    drive: DriveId,
    page: &PageRequest,
) -> Result<Page<NodeView>, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_drive(s, ctx, drive, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    let listed = tx.tree().list_trash(ctx.tenant, drive, page).await?;
    with_page_stars(tx.as_mut(), ctx, listed).await
}

async fn with_page_stars(
    tx: &mut dyn crate::uow::Tx,
    ctx: &RequestContext,
    page: Page<rustdrive_domain::Node>,
) -> Result<Page<NodeView>, AppError> {
    Ok(Page {
        items: with_stars(tx, ctx, page.items).await?,
        next: page.next,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::NodeKind;

    use super::super::testing::{file, folder};
    use super::super::{UpdateNode, trash_node, update_node};
    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;
    use crate::ports::tree_repo::{ChildOrder, ChildOrderKey};

    fn names(page: &Page<NodeView>) -> Vec<&str> {
        page.items.iter().map(|v| v.node.name.as_str()).collect()
    }

    fn list(parent: NodeId, order: ChildOrder, page: PageRequest) -> ListChildren {
        ListChildren {
            parent,
            query: ChildQuery {
                order,
                trashed: false,
            },
            page,
        }
    }

    #[tokio::test]
    async fn get_returns_the_node_with_the_callers_star() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;
        let ctx = world.ctx("alice");
        let star = UpdateNode {
            starred: Some(true),
            ..UpdateNode::new(a.id)
        };
        update_node(&world.services, &ctx, star, |_| Ok(()))
            .await
            .unwrap();

        let got = get_node(&world.services, &ctx, a.id).await.unwrap();

        assert_eq!(got.node.id, a.id);
        assert!(got.starred);
    }

    #[tokio::test]
    async fn get_of_an_unreadable_node_is_not_found() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let err = get_node(&world.services, &world.ctx("bob"), root.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn listing_orders_folders_first_and_pages_through_everything() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        for name in ["b-folder", "a-folder"] {
            folder(&world, "alice", root.id, name).await;
        }
        file(&world, &root, "z.pdf", 1).await;
        file(&world, &root, "c.pdf", 300).await;
        let ctx = world.ctx("alice");

        let first = list_children(
            &world.services,
            &ctx,
            list(root.id, ChildOrder::default(), PageRequest::first(3)),
        )
        .await
        .unwrap();
        assert_eq!(names(&first), ["a-folder", "b-folder", "c.pdf"]);
        let cursor = first.next.clone().unwrap();
        let second = list_children(
            &world.services,
            &ctx,
            list(
                root.id,
                ChildOrder::default(),
                PageRequest::after(cursor, 3),
            ),
        )
        .await
        .unwrap();
        assert_eq!(names(&second), ["z.pdf"]);
        assert!(second.next.is_none());

        let by_size = ChildOrder {
            key: ChildOrderKey::Size,
            descending: true,
            folders_first: false,
        };
        let sized = list_children(
            &world.services,
            &ctx,
            list(root.id, by_size, PageRequest::first(10)),
        )
        .await
        .unwrap();
        assert_eq!(sized.items[0].node.name.as_str(), "c.pdf");
    }

    #[tokio::test]
    async fn trashed_children_are_listed_only_on_request() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;
        folder(&world, "alice", root.id, "b").await;
        let ctx = world.ctx("alice");
        trash_node(&world.services, &ctx, a.id).await.unwrap();

        let mut cmd = list(root.id, ChildOrder::default(), PageRequest::first(10));
        let live = list_children(&world.services, &ctx, cmd.clone())
            .await
            .unwrap();
        cmd.query.trashed = true;
        let trashed = list_children(&world.services, &ctx, cmd).await.unwrap();

        assert_eq!(names(&live), ["b"]);
        assert_eq!(names(&trashed), ["a"]);
    }

    #[tokio::test]
    async fn listing_a_file_is_invalid() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let (f, _) = file(&world, &root, "f.pdf", 1).await;
        assert_eq!(f.kind, NodeKind::File);
        let err = list_children(
            &world.services,
            &world.ctx("alice"),
            list(f.id, ChildOrder::default(), PageRequest::first(10)),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }

    #[tokio::test]
    async fn the_trash_lists_only_what_was_trashed_and_needs_drive_access() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;
        folder(&world, "alice", a.id, "inner").await;
        let ctx = world.ctx("alice");
        trash_node(&world.services, &ctx, a.id).await.unwrap();

        let page = list_trash(&world.services, &ctx, drive.id, &PageRequest::first(10))
            .await
            .unwrap();
        assert_eq!(names(&page), ["a"]);

        let err = list_trash(
            &world.services,
            &world.ctx("bob"),
            drive.id,
            &PageRequest::first(10),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }
}
