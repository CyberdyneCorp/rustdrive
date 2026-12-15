//! Read a node, list a folder's children, and list a drive's trash.
//!
//! Pure reads: they run in read transactions at the request's consistency, so they may read a
//! replica (phase 7, decision S7). Access is checked first, through the authorization port,
//! which reads the primary.

use rustdrive_domain::{Access, DomainError, DriveId, Node, NodeId, Scope};

use super::{NodeView, reload, view, with_stars};
use crate::consistency;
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
    let mut read = s.uow.begin_read(consistency::current()).await?;
    let node = reload(read.repos(), ctx.tenant, id).await?;
    view(read.repos(), ctx, node).await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListChildren {
    pub parent: NodeId,
    pub query: ChildQuery,
    pub page: PageRequest,
}

/// Candidate children read and checked per round when the caller cannot read the folder: one
/// bulk check of the `ReBAC` graph per round (design D-2.5).
pub const FILTER_BATCH: u16 = 100;

/// Most candidate children one request checks in a folder the caller cannot read; past it the
/// page ends early, with a cursor after the last child checked.
pub const FILTER_SCAN_LIMIT: usize = 1_000;

/// One page of a folder's children (live ones, or trashed ones with `query.trashed`), in the
/// requested order, holding only children the caller can read (access-control spec, "Filtered
/// listings"). `invalid_request` when the parent is not a folder.
///
/// - **Parent readable**: every child is readable through its `parent` relation, so the page
///   is read without any further check (the parent-readable shortcut).
/// - **Parent unreadable**: only a child with a direct grant can be readable, so the candidates
///   are the children with a share-index row of the caller, of a group or of the organization
///   ([`TreeRepo::shared_children`](crate::ports::TreeRepo::shared_children)): the cost
///   follows the grants, not the size of the folder. They are read [`FILTER_BATCH`] at a time,
///   each batch checked with one
///   [`AuthzPort::readable_nodes`](crate::ports::AuthzPort::readable_nodes) call, and the
///   unreadable ones dropped, until the page is full, the candidates end, or
///   [`FILTER_SCAN_LIMIT`] were checked. The next cursor is the position of the last child
///   checked, so no child is skipped or listed twice.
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
    let mut read = s.uow.begin_read(consistency::current()).await?;
    with_page_stars(read.repos(), ctx, page).await
}

/// The page of a folder the caller reads.
async fn readable_folder_page(
    s: &Services,
    ctx: &RequestContext,
    cmd: &ListChildren,
) -> Result<Page<Node>, AppError> {
    let mut read = s.uow.begin_read(consistency::current()).await?;
    let parent = reload(read.repos(), ctx.tenant, cmd.parent).await?;
    if !parent.is_folder() {
        return Err(DomainError::NotAFolder(parent.id).into());
    }
    let page = read
        .repos()
        .tree()
        .list_children(ctx.tenant, parent.id, &cmd.query, &cmd.page)
        .await?;
    read.finish().await?;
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
    let mut next = cmd.page.after.clone();
    loop {
        let batch = candidates(s, ctx, cmd, next).await?;
        let nodes: Vec<Node> = batch.items.iter().map(|(node, _)| node.clone()).collect();
        let readable = s.authz.readable_nodes(ctx, &nodes).await?;
        next = filter.take(batch, &readable);
        if next.is_none() || filter.is_full() || filter.checked >= FILTER_SCAN_LIMIT {
            return finish(s, ctx, cmd, filter.items, next).await;
        }
    }
}

/// The readable children collected for one page.
struct Filter {
    items: Vec<Node>,
    limit: usize,
    /// Candidates checked so far.
    checked: usize,
}

impl Filter {
    fn new(limit: usize) -> Self {
        Self {
            items: Vec::with_capacity(limit),
            limit,
            checked: 0,
        }
    }

    fn is_full(&self) -> bool {
        self.items.len() == self.limit
    }

    /// Keeps the readable nodes of a batch until the page is full. Returns where the listing
    /// continues: after the last child checked, or `None` when no candidate is left.
    fn take(&mut self, batch: Batch, readable: &[bool]) -> Option<PageCursor> {
        let last = batch.items.len().saturating_sub(1);
        for (i, ((node, position), ok)) in batch.items.into_iter().zip(readable).enumerate() {
            self.checked += 1;
            if *ok {
                self.items.push(node);
            }
            if self.is_full() && i < last {
                return Some(position);
            }
        }
        batch.next
    }
}

/// A batch of candidates, each with its position in the listing.
struct Batch {
    items: Vec<(Node, PageCursor)>,
    next: Option<PageCursor>,
}

/// Up to [`FILTER_BATCH`] candidate children after `after`, read in their own transaction.
async fn candidates(
    s: &Services,
    ctx: &RequestContext,
    cmd: &ListChildren,
    after: Option<PageCursor>,
) -> Result<Batch, AppError> {
    let page = PageRequest {
        after,
        limit: FILTER_BATCH,
    };
    let mut read = s.uow.begin_read(consistency::current()).await?;
    let tree = read.repos().tree();
    let listed = tree
        .shared_children(ctx.tenant, cmd.parent, &ctx.subject, &cmd.query, &page)
        .await?;
    let items = listed
        .items
        .into_iter()
        .map(|node| {
            let position = tree.child_cursor(&cmd.query, &node);
            (node, position)
        })
        .collect();
    read.finish().await?;
    Ok(Batch {
        items,
        next: listed.next,
    })
}

/// The page of an unreadable folder: 404 if the first page found nothing readable.
async fn finish(
    s: &Services,
    ctx: &RequestContext,
    cmd: &ListChildren,
    items: Vec<Node>,
    next: Option<PageCursor>,
) -> Result<Page<Node>, AppError> {
    if items.is_empty() && cmd.page.after.is_none() {
        return Err(deny_listing(s, ctx, cmd).await);
    }
    Ok(Page { items, next })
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
    let mut read = s.uow.begin_read(consistency::current()).await?;
    let listed = read
        .repos()
        .tree()
        .list_trash(ctx.tenant, drive, page)
        .await?;
    with_page_stars(read.repos(), ctx, listed).await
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

    use super::super::testing::{file, folder, grant, quarantine, seed_children, share_with_group};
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
            grant(&world, &kids[k], ShareRole::Viewer, "bob").await;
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

    /// Pagination with denied candidates across page and batch boundaries: every readable child
    /// exactly once, in order, each page full until the last. Every child is shared with a
    /// group bob is not in, so each is a candidate the graph denies unless bob holds a grant.
    #[tokio::test]
    async fn denied_children_spanning_page_boundaries_are_skipped_without_gaps() {
        let world = rebac();
        let (_, root) = world.personal_drive("alice").await;
        let kids = seed_children(&world, &root, 260).await;
        let mut readable = Vec::new();
        for (i, k) in kids.iter().enumerate() {
            share_with_group(&world, k).await;
            if i % 7 == 3 || (100..104).contains(&i) {
                grant(&world, k, ShareRole::Viewer, "bob").await;
                readable.push(k.name.as_str().to_owned());
            }
        }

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

    /// Reviewer finding: a caller without any grant in a large folder they cannot read gets
    /// the 404 at once, without the server reading or checking its children.
    #[tokio::test]
    async fn a_stranger_listing_a_large_folder_costs_one_check() {
        let world = rebac();
        let (_, root) = world.personal_drive("alice").await;
        seed_children(&world, &root, 3_000).await;
        let before = world.graph.calls();

        let cmd = list(root.id, ChildOrder::default(), PageRequest::first(100));
        let err = list_children(&world.services, &world.ctx("bob"), cmd)
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::NotFound);
        assert_eq!(
            world.graph.calls() - before,
            1,
            "only the folder is checked"
        );
    }

    /// One request checks at most `FILTER_SCAN_LIMIT` candidates: past it the page ends short
    /// with a cursor after the last child checked, and the next page continues from there.
    #[tokio::test]
    async fn a_long_run_of_denied_candidates_ends_the_page_early() {
        let world = rebac();
        let (_, root) = world.personal_drive("alice").await;
        let mut kids = seed_children(&world, &root, 1_500).await;
        kids.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
        for k in &kids {
            share_with_group(&world, k).await;
        }
        for k in [&kids[0], &kids[1_400]] {
            grant(&world, k, ShareRole::Viewer, "bob").await;
        }
        let ctx = world.ctx("bob");
        let before = world.graph.calls();

        let cmd = list(root.id, ChildOrder::default(), PageRequest::first(10));
        let first = list_children(&world.services, &ctx, cmd).await.unwrap();

        assert_eq!(names(&first), [kids[0].name.as_str()]);
        let bulk_items = 25;
        let checks = FILTER_SCAN_LIMIT / bulk_items;
        assert_eq!(world.graph.calls() - before, 1 + checks);
        let cursor = first.next.clone().expect("more candidates follow");
        let cmd = list(
            root.id,
            ChildOrder::default(),
            PageRequest::after(cursor, 10),
        );
        let second = list_children(&world.services, &ctx, cmd).await.unwrap();
        assert_eq!(names(&second), [kids[1_400].name.as_str()]);
        assert!(second.next.is_none());
    }

    /// The cursor is the position of the last child checked, so a child removed or added before
    /// it between two pages neither repeats nor hides one after it.
    #[tokio::test]
    async fn the_cursor_survives_changes_before_it() {
        let world = rebac();
        let (_, root) = world.personal_drive("alice").await;
        let kids = seed_children(&world, &root, 6).await;
        for k in &kids {
            share_with_group(&world, k).await;
        }
        for k in [0, 2, 4] {
            grant(&world, &kids[k], ShareRole::Viewer, "bob").await;
        }
        let ctx = world.ctx("bob");
        let cmd = list(root.id, ChildOrder::default(), PageRequest::first(2));
        let first = list_children(&world.services, &ctx, cmd).await.unwrap();
        assert_eq!(names(&first), ["c000", "c002"]);

        let mut tx = world.uow.begin().await.unwrap();
        tx.tree()
            .delete_subtree(world.tenant(), kids[1].id)
            .await
            .unwrap();
        tx.tree()
            .delete_subtree(world.tenant(), kids[0].id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let cmd = list(
            root.id,
            ChildOrder::default(),
            PageRequest::after(first.next.unwrap(), 2),
        );
        let second = list_children(&world.services, &ctx, cmd).await.unwrap();
        assert_eq!(names(&second), ["c004"]);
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
            grant(&world, &upload, ShareRole::Viewer, "bob").await;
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
