//! Read a node, list a folder's children, and list a drive's trash.

use rustdrive_domain::{Access, DomainError, DriveId, Node, NodeId, Scope};

use super::{NodeView, reload, view, with_stars};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageCursor, PageRequest};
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

/// Children read and checked per round when the caller cannot read the folder: one bulk check
/// of the `ReBAC` graph per round (design D-2.5).
pub const FILTER_BATCH: u16 = 100;

/// One page of a folder's children (live ones, or trashed ones with `query.trashed`), in the
/// requested order, holding only children the caller can read (access-control spec, "Filtered
/// listings"). `invalid_request` when the parent is not a folder.
///
/// - **Parent readable**: every child is readable through its `parent` relation, so the page
///   is read without any further check (the parent-readable shortcut).
/// - **Parent unreadable**: children are read [`FILTER_BATCH`] at a time, each batch checked
///   with one [`AuthzPort::readable_nodes`](crate::ports::AuthzPort::readable_nodes) call, and
///   the unreadable ones dropped, until the page is full or the folder ends. The next cursor
///   continues right after the last child checked, so no child is skipped or listed twice.
/// - A first page that finds nothing readable in a folder the caller cannot read is 404,
///   exactly as for a folder that does not exist (A15), and the denial is recorded.
///
/// Quarantined children are never listed (decision B9: the tree repository hides them).
pub async fn list_children(
    s: &Services,
    ctx: &RequestContext,
    cmd: ListChildren,
) -> Result<Page<NodeView>, AppError> {
    ctx.require_scope(Scope::Read)?;
    let readable_parent = s.authz.node_access(ctx, cmd.parent).await?.is_some();
    let page = if readable_parent {
        readable_folder_page(s, ctx, &cmd).await?
    } else {
        filtered_page(s, ctx, &cmd).await?
    };
    let mut tx = s.uow.begin().await?;
    with_page_stars(tx.as_mut(), ctx, page).await
}

/// The page of a folder the caller reads.
async fn readable_folder_page(
    s: &Services,
    ctx: &RequestContext,
    cmd: &ListChildren,
) -> Result<Page<Node>, AppError> {
    let mut tx = s.uow.begin().await?;
    let parent = reload(tx.as_mut(), ctx.tenant, cmd.parent).await?;
    if !parent.is_folder() {
        return Err(DomainError::NotAFolder(parent.id).into());
    }
    let page = tx
        .tree()
        .list_children(ctx.tenant, parent.id, &cmd.query, &cmd.page)
        .await?;
    tx.rollback().await?;
    Ok(page)
}

/// The page of a folder the caller cannot read: its readable children only. Each round reads
/// and checks in its own steps, because the authorization port may read the database too.
async fn filtered_page(
    s: &Services,
    ctx: &RequestContext,
    cmd: &ListChildren,
) -> Result<Page<Node>, AppError> {
    let mut filter = Filter::new(cmd.page.limit_usize());
    let mut after = cmd.page.after.clone();
    loop {
        let batch = children(s, ctx, cmd, after.clone(), FILTER_BATCH).await?;
        let readable = s.authz.readable_nodes(ctx, &batch.items).await?;
        let Some(filled_at) = filter.take(batch.items, readable) else {
            match batch.next {
                Some(cursor) => after = Some(cursor),
                None => return finish(s, ctx, cmd, filter.items).await,
            }
            continue;
        };
        // The page filled up inside the batch: continue after its last checked child.
        let next = if filled_at < batch.len {
            position_after(s, ctx, cmd, after, filled_at).await?
        } else {
            batch.next
        };
        return Ok(Page {
            items: filter.items,
            next,
        });
    }
}

/// The readable children collected for one page.
struct Filter {
    items: Vec<Node>,
    limit: usize,
}

impl Filter {
    fn new(limit: usize) -> Self {
        Self {
            items: Vec::with_capacity(limit),
            limit,
        }
    }

    /// Keeps the readable nodes of a batch until the page is full. Returns how many nodes of
    /// the batch were checked when the page filled up, `None` while it is not full.
    fn take(&mut self, batch: Vec<Node>, readable: Vec<bool>) -> Option<usize> {
        for (checked, (node, ok)) in batch.into_iter().zip(readable).enumerate() {
            if ok {
                self.items.push(node);
            }
            if self.items.len() == self.limit {
                return Some(checked + 1);
            }
        }
        None
    }
}

/// A batch of children read in its own transaction.
struct Batch {
    items: Vec<Node>,
    len: usize,
    next: Option<PageCursor>,
}

/// Up to `limit` children after `after`; 404 unless the parent is a folder.
async fn children(
    s: &Services,
    ctx: &RequestContext,
    cmd: &ListChildren,
    after: Option<PageCursor>,
    limit: u16,
) -> Result<Batch, AppError> {
    let mut tx = s.uow.begin().await?;
    let parent = tx.tree().get(ctx.tenant, cmd.parent).await?;
    if !parent.as_ref().is_some_and(Node::is_folder) {
        tx.rollback().await?;
        return Err(deny_listing(s, ctx, cmd).await);
    }
    let page = PageRequest { after, limit };
    let listed = tx
        .tree()
        .list_children(ctx.tenant, cmd.parent, &cmd.query, &page)
        .await?;
    tx.rollback().await?;
    Ok(Batch {
        len: listed.items.len(),
        items: listed.items,
        next: listed.next,
    })
}

/// The repository position right after the `checked`-th child following `after`.
async fn position_after(
    s: &Services,
    ctx: &RequestContext,
    cmd: &ListChildren,
    after: Option<PageCursor>,
    checked: usize,
) -> Result<Option<PageCursor>, AppError> {
    let limit = u16::try_from(checked).map_err(AppError::internal)?;
    Ok(children(s, ctx, cmd, after, limit).await?.next)
}

/// The last page of an unreadable folder: 404 if the first page found nothing readable.
async fn finish(
    s: &Services,
    ctx: &RequestContext,
    cmd: &ListChildren,
    items: Vec<Node>,
) -> Result<Page<Node>, AppError> {
    if items.is_empty() && cmd.page.after.is_none() {
        return Err(deny_listing(s, ctx, cmd).await);
    }
    Ok(Page::last(items))
}

/// 404 for a folder the caller cannot read, as for one that does not exist; recorded.
async fn deny_listing(s: &Services, ctx: &RequestContext, cmd: &ListChildren) -> AppError {
    access::deny_node(s, ctx, cmd.parent, false, Access::Read).await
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
    page: Page<Node>,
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

    use rustdrive_domain::{EventKind, ShareRole};

    use super::super::testing::{file, folder, grant, quarantine, seed_children};
    use super::super::{UpdateNode, trash_node, update_node};
    use crate::error::ErrorCode;
    use crate::fakes::{FakeWorld, TestAuthz};
    use crate::ports::tree_repo::{ChildOrder, ChildOrderKey};
    use crate::uow::UnitOfWork;

    fn rebac() -> FakeWorld {
        FakeWorld::with_authz(TestAuthz::Rebac)
    }

    /// Every page of `parent` for `who`, `size` at a time.
    async fn walk(world: &FakeWorld, who: &str, parent: NodeId, size: u16) -> Vec<Vec<String>> {
        let ctx = world.ctx(who);
        let mut pages = Vec::new();
        let mut page = PageRequest::first(size);
        loop {
            let cmd = list(parent, ChildOrder::default(), page.clone());
            let listed = list_children(&world.services, &ctx, cmd).await.unwrap();
            pages.push(names(&listed).iter().map(|n| (*n).to_owned()).collect());
            match listed.next {
                Some(cursor) => page = PageRequest::after(cursor, size),
                None => return pages,
            }
        }
    }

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

    /// Access-control spec, "Mixed-permission folder": without read on the folder, the
    /// listing holds exactly the children granted directly, one bulk check for the page.
    #[tokio::test]
    async fn a_mixed_permission_folder_lists_only_the_readable_children() {
        let world = rebac();
        let (_, root) = world.personal_drive("alice").await;
        let kids = seed_children(&world, &root, 10).await;
        for k in [0, 2, 3, 5, 7, 9] {
            grant(&world, &kids[k], ShareRole::Viewer, "bob");
        }
        let before = world.graph.calls();

        let pages = walk(&world, "bob", root.id, 100).await;

        assert_eq!(pages, [["c000", "c002", "c003", "c005", "c007", "c009"]]);
        assert_eq!(
            world.graph.calls() - before,
            2,
            "the folder, then one bulk check of the ten children"
        );
    }

    /// The parent-readable shortcut: the children of a folder the caller reads need no check.
    #[tokio::test]
    async fn children_of_a_readable_folder_cost_no_check() {
        let world = rebac();
        let (_, root) = world.personal_drive("alice").await;
        seed_children(&world, &root, 250).await;
        let before = world.graph.calls();

        let pages = walk(&world, "alice", root.id, 100).await;

        assert_eq!(
            pages.iter().map(Vec::len).collect::<Vec<_>>(),
            [100, 100, 50]
        );
        assert_eq!(
            world.graph.calls() - before,
            3,
            "one check of the folder per page"
        );
    }

    /// Pagination with denied children across page and batch boundaries: every readable child
    /// exactly once, in order, each page full until the last.
    #[tokio::test]
    async fn denied_children_spanning_page_boundaries_are_skipped_without_gaps() {
        let world = rebac();
        let (_, root) = world.personal_drive("alice").await;
        let kids = seed_children(&world, &root, 260).await;
        let readable: Vec<String> = kids
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 7 == 3 || (100..104).contains(i))
            .map(|(_, k)| {
                grant(&world, k, ShareRole::Viewer, "bob");
                k.name.as_str().to_owned()
            })
            .collect();

        for size in [1, 4, 10, 100] {
            let pages = walk(&world, "bob", root.id, size).await;
            let (last, full) = pages.split_last().unwrap();
            assert!(
                full.iter().all(|p| p.len() == usize::from(size)),
                "size {size}"
            );
            assert!(last.len() <= usize::from(size));
            assert_eq!(pages.concat(), readable, "size {size}");
        }
    }

    /// A folder the caller cannot read and holds nothing readable in is 404, like a missing one,
    /// and the denial is recorded.
    #[tokio::test]
    async fn an_unreadable_folder_without_readable_children_is_not_found() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        seed_children(&world, &root, 3).await;
        let (f, _) = file(&world, &root, "f.pdf", 1).await;
        let missing = NodeId::from_uuid(uuid::Uuid::from_u128(0xDEAD));

        for target in [root.id, f.id, missing] {
            let cmd = list(target, ChildOrder::default(), PageRequest::first(10));
            let err = list_children(&world.services, &world.ctx("bob"), cmd)
                .await
                .unwrap_err();
            assert_eq!(err.code(), ErrorCode::NotFound);
        }
        let denials = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(denials.len(), 3);
        assert_eq!(denials[0].payload["target"], root.id.to_string());
        assert_eq!(denials[0].payload["needed"], "read");
    }

    /// Decision B9: a quarantined upload is not listed, nor readable, for anyone, whatever the
    /// authorization backend; it shows up once released.
    #[tokio::test]
    async fn a_quarantined_child_is_invisible_until_released() {
        for backend in [TestAuthz::Phase1, TestAuthz::Rebac] {
            let world = FakeWorld::with_authz(backend);
            let (_, root) = world.personal_drive("alice").await;
            let shared = folder(&world, "alice", root.id, "inbox").await;
            let (upload, _) = file(&world, &shared, "upload.pdf", 1).await;
            file(&world, &shared, "kept.pdf", 1).await;
            grant(&world, &upload, ShareRole::Viewer, "bob");
            quarantine(&world, &upload).await;

            let pages = walk(&world, "alice", shared.id, 10).await;
            assert_eq!(pages, [["kept.pdf"]], "{backend:?}");
            let err = get_node(&world.services, &world.ctx("alice"), upload.id)
                .await
                .unwrap_err();
            assert_eq!(err.code(), ErrorCode::NotFound, "{backend:?}");
            if backend == TestAuthz::Rebac {
                let cmd = list(shared.id, ChildOrder::default(), PageRequest::first(10));
                let err = list_children(&world.services, &world.ctx("bob"), cmd)
                    .await
                    .unwrap_err();
                assert_eq!(
                    err.code(),
                    ErrorCode::NotFound,
                    "a grant does not reveal it"
                );
            }

            let mut tx = world.uow.begin().await.unwrap();
            tx.tree()
                .release_quarantine(world.tenant(), upload.id)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let pages = walk(&world, "alice", shared.id, 10).await;
            assert_eq!(pages, [["kept.pdf", "upload.pdf"]], "{backend:?}");
        }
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
