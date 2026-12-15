//! [`AuthzPort`] answered by the `ReBAC` graph (decision B1).
//!
//! Use cases keep asking `AuthzPort` for an access level. This adapter turns each question into
//! bulk checks of the access levels on the node's or drive's object and returns the highest
//! one allowed:
//!
//! - **One node** ([`AuthzPort::node_access`]): one bulk check of the four permissions.
//! - **Many nodes** ([`AuthzPort::nodes_access`], listings): every parent that holds at least two
//!   of the nodes is checked first. A node inherits its parent's permissions through its
//!   `parent` tuple, so it holds at least the parent's level and only the higher levels are
//!   checked; below a parent the caller manages, nothing is (the parent-readable shortcut,
//!   design D-2.5).
//! - **Readable nodes** ([`AuthzPort::readable_nodes`], listing and change-feed filters): one
//!   `read` item per node (design D-2.5).
//! - **A drive** ([`AuthzPort::drive_access`]): the drive's permissions, raised by the root
//!   folder's up to `write`. A shared-drive member holds `drive#member` (read) and an `editor`
//!   grant on the root folder (B2), so they keep the phase-1 `write`; `manage` on a drive only
//!   ever comes from the drive itself, and a caller who cannot read the drive gets nothing from
//!   a grant on its root folder.
//! - **Readers among users** ([`AuthzPort::readers_among`], comment mentions): one `read`
//!   check per user, sent concurrently through the decision cache, since a bulk check is for one
//!   user only (decision C7).
//! - **Readable drives**: candidates from the Postgres membership rows, each confirmed by the
//!   graph as above. Never `lookup_resources`: Pyloros answers 503 once its walk passes 10,000
//!   objects or 20,000 relationship rows, and the walk from one drive membership covers every
//!   node of the drive through the `parent` tuples (design D-2.5).
//!
//! The items of one rating go out in bulk checks of [`CHUNK_ITEMS`], up to [`MAX_LANES`] at a time.
//! Pyloros evaluates a bulk check's items one after another, about 19 SQL statements for a file
//! the caller reads through the drive, so a request's duration grows with its items and a large
//! one can pass `authz.pyloros.request_timeout_ms` (change `bound-bulk-check-latency`).
//!
//! It fails closed: an undetermined decision or an unreachable graph is 503 `unavailable`,
//! never a denial and never an allow. Objects of another tenant answer `None` without a port
//! call (task 2.6).

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use rustdrive_domain::{
    Access, BulkCheck, Check, DomainError, Drive, DriveId, Node, NodeId, ObjectRef, SubjectId,
};
use tokio::sync::{Semaphore, SemaphorePermit};

use super::relationships::parent_object;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::{AuthzPort, RebacPort};
use crate::uow::UnitOfWork;

/// Nodes of one parent in a [`AuthzPort::nodes_access`] request from which the parent is
/// checked first: for a single node the extra round trip saves nothing.
const SHORTCUT_MIN_CHILDREN: usize = 2;

/// Items per bulk check, well under Pyloros' limit of 100: at the slowest rate seen in CI
/// (9 ms per item) a request stays under a quarter of the default 1 s timeout.
const CHUNK_ITEMS: usize = 25;
/// Bulk checks one rating sends at a time.
const MAX_LANES: usize = 4;
/// Bulk checks in flight beyond one per rating, over every rating of one [`RebacAuthz`].
/// Pyloros v0.1.0 serves everything from 15 database connections by default.
const EXTRA_LANES: usize = 8;

/// One item to check: the index of its query, the object and the level.
type Item = (usize, ObjectRef, Access);

/// One object to rate, known to hold at least `floor`, asked about levels up to `ceiling`.
#[derive(Debug, Clone, Copy)]
struct Query {
    object: ObjectRef,
    floor: Option<Access>,
    ceiling: Access,
}

impl Query {
    fn new(object: ObjectRef) -> Self {
        Self {
            object,
            floor: None,
            ceiling: Access::Manage,
        }
    }

    /// Only whether the caller holds `level`: one item.
    fn only(object: ObjectRef, level: Access) -> Self {
        Self {
            object,
            floor: None,
            ceiling: level,
        }
    }

    /// The levels still to check: those above the floor, up to the ceiling.
    fn levels(self) -> impl Iterator<Item = Access> {
        Access::ALL.into_iter().filter(move |level| {
            *level <= self.ceiling && self.floor.is_none_or(|floor| *level > floor)
        })
    }
}

/// `AuthzPort` over a [`RebacPort`]; reads nodes and drives through `uow` to learn their
/// object type, parent and root folder.
#[derive(Debug, Clone)]
pub struct RebacAuthz {
    rebac: Arc<dyn RebacPort>,
    uow: Arc<dyn UnitOfWork>,
    memberships: Arc<dyn AuthzPort>,
    /// The [`EXTRA_LANES`] left; shared by clones.
    extra_lanes: Arc<Semaphore>,
}

impl RebacAuthz {
    /// `memberships` names the candidate drives of [`AuthzPort::readable_drives`]: the
    /// phase-1 Postgres `AuthzPort`, which reads drive membership rows. The graph has the final
    /// say on each candidate.
    pub fn new(
        rebac: Arc<dyn RebacPort>,
        uow: Arc<dyn UnitOfWork>,
        memberships: Arc<dyn AuthzPort>,
    ) -> Self {
        Self {
            rebac,
            uow,
            memberships,
            extra_lanes: Arc::new(Semaphore::new(EXTRA_LANES)),
        }
    }

    /// The caller's highest access level on each object, in input order. An object of another
    /// tenant is `None` without a port call (task 2.6).
    pub async fn access_to(
        &self,
        ctx: &RequestContext,
        objects: &[ObjectRef],
    ) -> Result<Vec<Option<Access>>, AppError> {
        let queries: Vec<Query> = objects.iter().copied().map(Query::new).collect();
        self.rate(ctx, &queries).await
    }

    /// Whether the caller holds `level` on each object, in input order: one item per object.
    /// An object of another tenant is `false` without a port call.
    pub async fn holds(
        &self,
        ctx: &RequestContext,
        objects: &[ObjectRef],
        level: Access,
    ) -> Result<Vec<bool>, AppError> {
        let queries: Vec<Query> = objects.iter().map(|o| Query::only(*o, level)).collect();
        let rated = self.rate(ctx, &queries).await?;
        Ok(rated.into_iter().map(|l| l.is_some()).collect())
    }

    /// The highest allowed level of each query, never below its floor. The items go out in
    /// bulk checks of [`CHUNK_ITEMS`], several at a time ([`Self::lanes`]); one that fails, or
    /// leaves an item undecided, fails the whole rating.
    async fn rate(
        &self,
        ctx: &RequestContext,
        queries: &[Query],
    ) -> Result<Vec<Option<Access>>, AppError> {
        let items: Vec<Item> = queries
            .iter()
            .enumerate()
            .filter(|(_, q)| q.object.tenant() == ctx.tenant)
            .flat_map(|(index, q)| q.levels().map(move |level| (index, q.object, level)))
            .collect();
        let chunks: Vec<_> = items
            .chunks(CHUNK_ITEMS)
            .map(|chunk| self.allowed(ctx, chunk))
            .collect();
        let extra = self.lanes(chunks.len());
        let allowed: Vec<Vec<bool>> = stream::iter(chunks)
            .buffered(1 + extra.len())
            .try_collect()
            .await?;
        let mut best: Vec<Option<Access>> = queries.iter().map(|q| q.floor).collect();
        for ((index, _, level), allowed) in items.iter().zip(allowed.into_iter().flatten()) {
            if allowed {
                best[*index] = best[*index].max(Some(*level));
            }
        }
        Ok(best)
    }

    /// The lanes a rating of `chunks` bulk checks gets beyond its own, held until the permits
    /// drop. Never waits: when the others took them all, the rating sends one check at a time,
    /// so a busy or stuck graph cannot queue ratings behind each other.
    fn lanes(&self, chunks: usize) -> Vec<SemaphorePermit<'_>> {
        (1..chunks.min(MAX_LANES))
            .map_while(|_| self.extra_lanes.try_acquire().ok())
            .collect()
    }

    /// Whether each item of `chunk` is allowed, in order, by one bulk check.
    async fn allowed(&self, ctx: &RequestContext, chunk: &[Item]) -> Result<Vec<bool>, AppError> {
        let wanted = chunk.iter().map(|(_, object, level)| (*object, *level));
        let bulk = BulkCheck::new(ctx.tenant, ctx.subject.clone(), wanted.collect())
            .map_err(cross_tenant)?;
        let decisions = self.rebac.check_bulk(&bulk).await?;
        if decisions.len() != chunk.len() {
            // An item the graph did not answer is undetermined: 503, never a denial.
            return Err(AppError::unavailable(
                "the authorization graph answered a bulk check partially",
            ));
        }
        let decided = decisions.into_iter().map(|d| Ok(d.allowed()?));
        decided.collect()
    }

    /// Rates `nodes`, checking first every parent that holds several of them (module docs).
    ///
    /// Below a parent the caller reads, a child's floor is the parent's level and the graph is
    /// asked only about higher levels, so the graph cannot hide such a child. Anything that must
    /// hide a node regardless of its parent is therefore filtered in the node reads, not in the
    /// graph: [`Self::nodes`] reads through `TreeRepo::get`, which does not see quarantined
    /// nodes (decision B9), so they answer `None` before any rating. The parent is the Postgres one: between a move's
    /// commit and the delivery (or compensation) of its `parent` tuple, a child moved into a
    /// readable folder is already rated by that folder (design D-2.5 accepts this window).
    async fn rate_nodes(
        &self,
        ctx: &RequestContext,
        nodes: &[&Node],
    ) -> Result<Vec<Option<Access>>, AppError> {
        let parents = shared_parents(nodes);
        let levels = self.access_to(ctx, &parents).await?;
        let floors: BTreeMap<ObjectRef, Option<Access>> = parents.into_iter().zip(levels).collect();
        let queries: Vec<Query> = nodes
            .iter()
            .map(|node| Query {
                floor: floors.get(&parent_object(node)).copied().flatten(),
                ..Query::new(ObjectRef::node(node))
            })
            .collect();
        self.rate(ctx, &queries).await
    }

    /// Rates each drive together with its root folder (module docs).
    async fn rate_drives(
        &self,
        ctx: &RequestContext,
        drives: &[Drive],
    ) -> Result<Vec<Option<Access>>, AppError> {
        let objects: Vec<ObjectRef> = drives
            .iter()
            .flat_map(|d| {
                [
                    ObjectRef::drive(d.tenant, d.id),
                    ObjectRef::folder(d.tenant, d.root),
                ]
            })
            .collect();
        let levels = self.access_to(ctx, &objects).await?;
        Ok(levels
            .chunks(2)
            .map(|pair| drive_level(pair[0], pair[1]))
            .collect())
    }

    /// The nodes in the caller's tenant, `None` for unknown ones, in input order.
    async fn nodes(
        &self,
        ctx: &RequestContext,
        ids: &[NodeId],
    ) -> Result<Vec<Option<Node>>, AppError> {
        let mut tx = self.uow.begin().await?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(tx.tree().get(ctx.tenant, *id).await?);
        }
        tx.rollback().await?;
        Ok(out)
    }

    /// The drives in the caller's tenant; unknown ones are left out.
    async fn drives(&self, ctx: &RequestContext, ids: &[DriveId]) -> Result<Vec<Drive>, AppError> {
        let mut tx = self.uow.begin().await?;
        let drives = tx.drives().get_many(ctx.tenant, ids).await?;
        tx.rollback().await?;
        Ok(drives)
    }
}

/// The parents (folders, or the drive for a root folder) of at least
/// [`SHORTCUT_MIN_CHILDREN`] of `nodes`.
fn shared_parents(nodes: &[&Node]) -> Vec<ObjectRef> {
    let mut children: BTreeMap<ObjectRef, usize> = BTreeMap::new();
    for node in nodes {
        *children.entry(parent_object(node)).or_default() += 1;
    }
    children
        .into_iter()
        .filter(|(_, count)| *count >= SHORTCUT_MIN_CHILDREN)
        .map(|(parent, _)| parent)
        .collect()
}

/// A drive's access: its own level, raised by its root folder's up to `write`; nothing without
/// read on the drive itself.
fn drive_level(drive: Option<Access>, root: Option<Access>) -> Option<Access> {
    let own = drive?;
    Some(own.max(root.map_or(own, |r| r.min(Access::Write))))
}

fn cross_tenant(err: DomainError) -> AppError {
    match err {
        DomainError::CrossTenant => AppError::not_found(),
        other => other.into(),
    }
}

#[async_trait]
impl AuthzPort for RebacAuthz {
    /// One bulk check of the four permissions on the node.
    async fn node_access(
        &self,
        ctx: &RequestContext,
        node: NodeId,
    ) -> Result<Option<Access>, AppError> {
        let Some(node) = self.nodes(ctx, &[node]).await?.pop().flatten() else {
            return Ok(None);
        };
        let level = self.access_to(ctx, &[ObjectRef::node(&node)]).await?;
        Ok(level.into_iter().next().flatten())
    }

    async fn nodes_access(
        &self,
        ctx: &RequestContext,
        ids: &[NodeId],
    ) -> Result<Vec<Option<Access>>, AppError> {
        let found = self.nodes(ctx, ids).await?;
        let known: Vec<&Node> = found.iter().flatten().collect();
        let mut levels = self.rate_nodes(ctx, &known).await?.into_iter();
        Ok(found
            .iter()
            .map(|n| n.as_ref().and_then(|_| levels.next().flatten()))
            .collect())
    }

    /// One `read` item per node, without reading the nodes again: they come from the tree
    /// repository, which hides quarantined nodes.
    async fn readable_nodes(
        &self,
        ctx: &RequestContext,
        nodes: &[Node],
    ) -> Result<Vec<bool>, AppError> {
        let objects: Vec<ObjectRef> = nodes.iter().map(ObjectRef::node).collect();
        self.holds(ctx, &objects, Access::Read).await
    }

    /// One `read` check per user, concurrently; an unknown or quarantined node is readable by
    /// nobody, without a port call.
    async fn readers_among(
        &self,
        ctx: &RequestContext,
        node: NodeId,
        users: &[SubjectId],
    ) -> Result<Vec<bool>, AppError> {
        let Some(node) = self.nodes(ctx, &[node]).await?.pop().flatten() else {
            return Ok(vec![false; users.len()]);
        };
        let object = ObjectRef::node(&node);
        let checks = users.iter().map(|user| async move {
            let check =
                Check::new(ctx.tenant, user.clone(), Access::Read, object).map_err(cross_tenant)?;
            let decision = self.rebac.check(&check).await?;
            Ok::<bool, AppError>(decision.allowed()?)
        });
        futures::future::try_join_all(checks).await
    }

    async fn drive_access(
        &self,
        ctx: &RequestContext,
        drive: DriveId,
    ) -> Result<Option<Access>, AppError> {
        let drives = self.drives(ctx, &[drive]).await?;
        Ok(self.rate_drives(ctx, &drives).await?.pop().flatten())
    }

    /// The drives the membership rows name, each confirmed (and its level read) by the graph.
    async fn readable_drives(
        &self,
        ctx: &RequestContext,
    ) -> Result<Vec<(DriveId, Access)>, AppError> {
        let candidates: Vec<DriveId> = self
            .memberships
            .readable_drives(ctx)
            .await?
            .into_iter()
            .map(|(drive, _)| drive)
            .collect();
        let drives = self.drives(ctx, &candidates).await?;
        let levels = self.rate_drives(ctx, &drives).await?;
        Ok(drives
            .iter()
            .zip(levels)
            .filter_map(|(drive, level)| level.map(|l| (drive.id, l)))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::{
        DriveRole, NewNode, NodeKind, NodeName, Relationship, ScopedSubject, ShareRole, SubjectId,
        TenantId,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use uuid::Uuid;

    use crate::error::ErrorCode;
    use crate::fakes::{FakeRebac, FakeWorld, TestAuthz};
    use crate::ports::{Clock, Decision, IdGen, RebacError};

    struct Fixture {
        world: FakeWorld,
        rebac: Arc<FakeRebac>,
        authz: RebacAuthz,
    }

    fn fixture() -> Fixture {
        let world = FakeWorld::new();
        let rebac = Arc::new(FakeRebac::default());
        let authz = RebacAuthz::new(rebac.clone(), world.uow.clone(), world.authz.clone());
        Fixture {
            world,
            rebac,
            authz,
        }
    }

    /// A world whose graph mirrors its database, and a `RebacAuthz` over that graph.
    fn mirrored() -> (FakeWorld, RebacAuthz) {
        let world = FakeWorld::with_authz(TestAuthz::Rebac);
        let authz = RebacAuthz::new(world.graph.clone(), world.uow.clone(), world.authz.clone());
        (world, authz)
    }

    fn user(world: &FakeWorld, name: &str) -> ScopedSubject {
        ScopedSubject::caller(world.tenant(), SubjectId::new(name))
    }

    /// Seeds `count` folders in `parent`.
    async fn children(world: &FakeWorld, parent: &Node, count: usize) -> Vec<Node> {
        let mut out = Vec::new();
        let mut tx = world.uow.begin().await.unwrap();
        for i in 0..count {
            let new = NewNode {
                id: NodeId::from_uuid(world.ids.next()),
                kind: NodeKind::Folder,
                name: NodeName::parse(format!("f{i}")).unwrap(),
                created_by: SubjectId::new("alice"),
                at: world.clock.now(),
            };
            let node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
            tx.tree().insert(&node).await.unwrap();
            out.push(node);
        }
        tx.commit().await.unwrap();
        out
    }

    fn ids(nodes: &[Node]) -> Vec<NodeId> {
        nodes.iter().map(|n| n.id).collect()
    }

    #[tokio::test]
    async fn the_highest_granted_level_is_the_access() {
        let f = fixture();
        let (drive, root) = f.world.personal_drive("alice").await;
        let t = f.world.tenant();
        let drive_ref = ObjectRef::drive(t, drive.id);
        let root_ref = ObjectRef::node(&root);
        f.rebac.seed([
            Relationship::parent(root_ref, drive_ref).unwrap(),
            Relationship::drive_role(drive_ref, DriveRole::Organizer, &user(&f.world, "alice"))
                .unwrap(),
            Relationship::grant(root_ref, ShareRole::Commenter, &user(&f.world, "bob")).unwrap(),
        ]);

        let alice = f.world.ctx("alice");
        let bob = f.world.ctx("bob");
        assert_eq!(
            f.authz.node_access(&alice, root.id).await.unwrap(),
            Some(Access::Manage)
        );
        assert_eq!(
            f.authz.node_access(&bob, root.id).await.unwrap(),
            Some(Access::Comment)
        );
        assert_eq!(f.authz.drive_access(&bob, drive.id).await.unwrap(), None);
        assert_eq!(
            f.authz.readable_drives(&alice).await.unwrap(),
            [(drive.id, Access::Manage)]
        );
        let missing = NodeId::from_uuid(Uuid::from_u128(0xDEAD));
        assert_eq!(
            f.authz
                .nodes_access(&bob, &[missing, root.id])
                .await
                .unwrap(),
            [None, Some(Access::Comment)]
        );
    }

    /// One bulk check of the four levels answers a single node; an unknown node costs none.
    #[tokio::test]
    async fn one_node_is_one_bulk_check() {
        let (world, authz) = mirrored();
        let (_, root) = world.personal_drive("alice").await;
        let alice = world.ctx("alice");
        assert_eq!(
            authz.node_access(&alice, root.id).await.unwrap(),
            Some(Access::Manage)
        );
        assert_eq!(world.graph.calls(), 1);
        let missing = NodeId::from_uuid(Uuid::from_u128(0xDEAD));
        assert_eq!(authz.node_access(&alice, missing).await.unwrap(), None);
        assert_eq!(world.graph.calls(), 1);
    }

    /// The parent-readable shortcut: below a folder the caller manages, its children need no
    /// check of their own.
    #[tokio::test]
    async fn children_of_a_managed_folder_cost_one_check_of_the_folder() {
        let (world, authz) = mirrored();
        let (_, root) = world.personal_drive("alice").await;
        let kids = children(&world, &root, 150).await;
        let levels = authz
            .nodes_access(&world.ctx("alice"), &ids(&kids))
            .await
            .unwrap();
        assert!(levels.iter().all(|l| *l == Some(Access::Manage)));
        assert_eq!(world.graph.calls(), 1, "only the parent was checked");
    }

    /// Below a folder the caller reads, children are checked only for the higher levels, so a
    /// direct grant on one child still raises it.
    #[tokio::test]
    async fn children_of_a_readable_folder_keep_their_own_higher_grants() {
        let (world, authz) = mirrored();
        let (_, root) = world.personal_drive("alice").await;
        let kids = children(&world, &root, 3).await;
        world.graph.seed([
            Relationship::grant(
                ObjectRef::node(&root),
                ShareRole::Viewer,
                &user(&world, "bob"),
            )
            .unwrap(),
            Relationship::grant(
                ObjectRef::node(&kids[1]),
                ShareRole::Editor,
                &user(&world, "bob"),
            )
            .unwrap(),
        ]);
        let levels = authz
            .nodes_access(&world.ctx("bob"), &ids(&kids))
            .await
            .unwrap();
        assert_eq!(
            levels,
            [Some(Access::Read), Some(Access::Write), Some(Access::Read)]
        );
        assert_eq!(
            world.graph.calls(),
            2,
            "the parent, then 9 items in one bulk"
        );
    }

    /// Below an unreadable folder, every child needs all four levels: 30 children are 120 items,
    /// five bulk checks of at most 25.
    #[tokio::test]
    async fn children_of_an_unreadable_folder_are_checked_in_bulks() {
        let (world, authz) = mirrored();
        let (_, root) = world.personal_drive("alice").await;
        let kids = children(&world, &root, 30).await;
        let grants = kids.iter().step_by(2).map(|k| {
            Relationship::grant(ObjectRef::node(k), ShareRole::Viewer, &user(&world, "bob"))
                .unwrap()
        });
        world.graph.seed(grants.collect::<Vec<_>>());
        let levels = authz
            .nodes_access(&world.ctx("bob"), &ids(&kids))
            .await
            .unwrap();
        for (i, level) in levels.iter().enumerate() {
            let expected = (i % 2 == 0).then_some(Access::Read);
            assert_eq!(*level, expected, "child {i}");
        }
        assert_eq!(
            world.graph.calls(),
            1 + 5,
            "the parent, then 120 items in five bulks"
        );
    }

    /// Listing filters ask one `read` item per node: 100 children of an unreadable folder are
    /// four bulk checks, 150 are six; another tenant's node is unreadable without a call.
    #[tokio::test]
    async fn readable_nodes_is_one_read_item_per_node() {
        let (world, authz) = mirrored();
        let (_, root) = world.personal_drive("alice").await;
        let kids = children(&world, &root, 150).await;
        let grants = kids.iter().step_by(3).map(|k| {
            Relationship::grant(ObjectRef::node(k), ShareRole::Viewer, &user(&world, "bob"))
                .unwrap()
        });
        world.graph.seed(grants.collect::<Vec<_>>());
        let bob = world.ctx("bob");

        let first = authz.readable_nodes(&bob, &kids[..100]).await.unwrap();
        assert_eq!(world.graph.calls(), 4);
        let all = authz.readable_nodes(&bob, &kids).await.unwrap();
        assert_eq!(world.graph.calls(), 10);
        assert_eq!(&all[..100], &first[..]);
        for (i, readable) in all.iter().enumerate() {
            assert_eq!(*readable, i % 3 == 0, "child {i}");
        }

        let mut theirs = kids[0].clone();
        theirs.tenant = world.other_tenant();
        assert_eq!(
            authz.readable_nodes(&bob, &[theirs]).await.unwrap(),
            [false]
        );
        assert_eq!(world.graph.calls(), 10, "no call for another tenant's node");
    }

    /// Hand-off from wave 2 (decision B9): the parent shortcut never rates a quarantined child,
    /// because the node reads do not see it. Its owner, who manages the folder, gets nothing.
    #[tokio::test]
    async fn a_quarantined_node_has_no_access_even_below_a_managed_folder() {
        let (world, authz) = mirrored();
        let (_, root) = world.personal_drive("alice").await;
        let kids = children(&world, &root, 3).await;
        let mut tx = world.uow.begin().await.unwrap();
        tx.tree()
            .quarantine(world.tenant(), kids[1].id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let alice = world.ctx("alice");

        assert_eq!(authz.node_access(&alice, kids[1].id).await.unwrap(), None);
        assert_eq!(
            authz.nodes_access(&alice, &ids(&kids)).await.unwrap(),
            [Some(Access::Manage), None, Some(Access::Manage)]
        );
    }

    /// B2: a shared-drive member reads the drive and writes through the root-folder grant, so
    /// they keep the phase-1 `write`; `manage` comes only from the drive.
    #[tokio::test]
    async fn drive_members_keep_write_and_root_grants_alone_open_no_drive() {
        let (world, authz) = mirrored();
        let (drive, root) = world.shared_drive("Team", "olga").await;
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        world.graph.seed([Relationship::grant(
            ObjectRef::node(&root),
            ShareRole::Owner,
            &user(&world, "carol"),
        )
        .unwrap()]);

        let level = |who: &'static str| {
            let ctx = world.ctx(who);
            let authz = authz.clone();
            async move { authz.drive_access(&ctx, drive.id).await.unwrap() }
        };
        assert_eq!(level("olga").await, Some(Access::Manage));
        assert_eq!(level("bob").await, Some(Access::Write));
        assert_eq!(
            level("carol").await,
            None,
            "a root grant is not a drive role"
        );
        assert_eq!(
            authz.readable_drives(&world.ctx("bob")).await.unwrap(),
            [(drive.id, Access::Write)]
        );
        assert_eq!(
            authz.node_access(&world.ctx("bob"), root.id).await.unwrap(),
            Some(Access::Write)
        );
    }

    #[test]
    fn a_drive_level_is_raised_by_its_root_up_to_write_only() {
        use Access::{Comment, Manage, Read, Write};
        assert_eq!(drive_level(None, Some(Manage)), None);
        assert_eq!(drive_level(Some(Read), None), Some(Read));
        assert_eq!(drive_level(Some(Read), Some(Comment)), Some(Comment));
        assert_eq!(drive_level(Some(Read), Some(Manage)), Some(Write));
        assert_eq!(drive_level(Some(Manage), Some(Manage)), Some(Manage));
    }

    /// A membership row the graph does not confirm (not yet backfilled, or revoked) lists
    /// nothing; the graph's level wins over the row's.
    #[tokio::test]
    async fn readable_drives_are_membership_candidates_confirmed_by_the_graph() {
        let f = fixture();
        let (drive, root) = f.world.personal_drive("alice").await;
        let drive_ref = ObjectRef::drive(f.world.tenant(), drive.id);
        let alice = f.world.ctx("alice");
        assert_eq!(f.authz.readable_drives(&alice).await.unwrap(), []);
        f.rebac.seed([
            Relationship::parent(ObjectRef::node(&root), drive_ref).unwrap(),
            Relationship::drive_role(drive_ref, DriveRole::Member, &user(&f.world, "alice"))
                .unwrap(),
        ]);
        assert_eq!(
            f.authz.readable_drives(&alice).await.unwrap(),
            [(drive.id, Access::Read)]
        );
    }

    /// Mentions (decision C7): one `read` check per user, each user's own grants deciding.
    #[tokio::test]
    async fn readers_among_checks_each_user() {
        let f = fixture();
        let (drive, root) = f.world.personal_drive("alice").await;
        let drive_ref = ObjectRef::drive(f.world.tenant(), drive.id);
        let root_ref = ObjectRef::node(&root);
        f.rebac.seed([
            Relationship::parent(root_ref, drive_ref).unwrap(),
            Relationship::drive_role(drive_ref, DriveRole::Organizer, &user(&f.world, "alice"))
                .unwrap(),
            Relationship::grant(root_ref, ShareRole::Viewer, &user(&f.world, "bob")).unwrap(),
        ]);
        let users = ["bob", "carol", "alice"].map(SubjectId::new);
        let alice = f.world.ctx("alice");
        let readers = f.authz.readers_among(&alice, root.id, &users);
        assert_eq!(readers.await.unwrap(), [true, false, true]);
        assert_eq!(f.rebac.calls(), 3, "one check per user");

        let missing = NodeId::from_uuid(Uuid::from_u128(0xDEAD));
        let none = f.authz.readers_among(&alice, missing, &users);
        assert_eq!(none.await.unwrap(), [false; 3]);
        assert_eq!(f.rebac.calls(), 3, "an unknown node costs no check");

        f.rebac.set_unavailable(true);
        let err = f.authz.readers_among(&alice, root.id, &users);
        assert_eq!(err.await.unwrap_err().code(), ErrorCode::Unavailable);
    }

    #[tokio::test]
    async fn an_unreachable_graph_is_unavailable_never_a_denial() {
        let f = fixture();
        let (drive, root) = f.world.personal_drive("alice").await;
        f.rebac.set_unavailable(true);
        let alice = f.world.ctx("alice");
        let unavailable = |err: AppError| assert_eq!(err.code(), ErrorCode::Unavailable);
        unavailable(f.authz.node_access(&alice, root.id).await.unwrap_err());
        unavailable(f.authz.nodes_access(&alice, &[root.id]).await.unwrap_err());
        unavailable(f.authz.drive_access(&alice, drive.id).await.unwrap_err());
        unavailable(f.authz.readable_drives(&alice).await.unwrap_err());
    }

    /// Past Pyloros' hop limit the graph cannot decide: 503, never a denial.
    #[tokio::test]
    async fn an_undetermined_decision_is_unavailable() {
        let f = fixture();
        let t = f.world.tenant();
        let drive = ObjectRef::drive(t, DriveId::from_uuid(Uuid::from_u128(1)));
        let mut chain = vec![drive];
        for i in 0..20 {
            chain.push(ObjectRef::folder(
                t,
                NodeId::from_uuid(Uuid::from_u128(100 + i)),
            ));
        }
        let parents = chain
            .windows(2)
            .map(|w| Relationship::parent(w[1], w[0]).unwrap());
        f.rebac.seed(parents.collect::<Vec<_>>());
        f.rebac.seed([Relationship::drive_role(
            drive,
            DriveRole::Organizer,
            &user(&f.world, "alice"),
        )
        .unwrap()]);
        let deepest = chain[chain.len() - 1];
        let err = f
            .authz
            .access_to(&f.world.ctx("alice"), &[deepest])
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
    }

    /// A graph that, like Pyloros, takes `per_item` for each item of a bulk check and answers
    /// `Unavailable` past the adapter's 1 s request timeout. It allows objects with an even ID.
    #[derive(Debug, Default)]
    struct SlowGraph {
        per_item: Duration,
        /// The ID of an object whose bulk check fails.
        fails_on: Option<u128>,
        /// The ID of an object it cannot decide.
        undecided: Option<u128>,
        in_flight: AtomicUsize,
        most_in_flight: AtomicUsize,
    }

    impl SlowGraph {
        fn decide(&self, object: ObjectRef) -> Decision {
            let id = object.id().as_u128();
            if self.undecided == Some(id) {
                Decision::Undetermined
            } else if id.is_multiple_of(2) {
                Decision::Allowed
            } else {
                Decision::Denied
            }
        }
    }

    #[async_trait]
    impl RebacPort for SlowGraph {
        async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
            Ok(self.decide(check.object()))
        }
        async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.most_in_flight.fetch_max(now, Ordering::SeqCst);
            let items = checks.items();
            let work = self.per_item * u32::try_from(items.len()).unwrap();
            let timeout = Duration::from_secs(1);
            tokio::time::sleep(work.min(timeout)).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            let failed =
                |(object, _): &(ObjectRef, Access)| self.fails_on == Some(object.id().as_u128());
            if work >= timeout || items.iter().any(failed) {
                return Err(RebacError::Unavailable("no answer within 1s".into()));
            }
            Ok(items
                .iter()
                .map(|(object, _)| self.decide(*object))
                .collect())
        }
        async fn lookup_resources(
            &self,
            _lookup: &rustdrive_domain::Lookup,
            _page: &crate::ports::LookupPage,
        ) -> Result<crate::ports::ResourcePage, RebacError> {
            unreachable!("ratings never look resources up")
        }
        async fn write(
            &self,
            _batch: &rustdrive_domain::RelationshipBatch,
        ) -> Result<(), RebacError> {
            unreachable!("ratings never write")
        }
    }

    /// `holds(read)` on the files 0 to `count` over `graph`, and how long it took.
    async fn rate_files(
        authz: &RebacAuthz,
        world: &FakeWorld,
        count: u128,
    ) -> (Result<Vec<bool>, AppError>, Duration) {
        let file = |i| ObjectRef::file(world.tenant(), NodeId::from_uuid(Uuid::from_u128(i)));
        let objects: Vec<ObjectRef> = (0..count).map(file).collect();
        let alice = world.ctx("alice");
        let started = tokio::time::Instant::now();
        let held = authz.holds(&alice, &objects, Access::Read).await;
        (held, started.elapsed())
    }

    fn over(graph: SlowGraph) -> (FakeWorld, Arc<SlowGraph>, RebacAuthz) {
        let world = FakeWorld::new();
        let graph = Arc::new(graph);
        let authz = RebacAuthz::new(graph.clone(), world.uow.clone(), world.authz.clone());
        (world, graph, authz)
    }

    /// Search spec, "Search latency": 200 candidates at the slowest rate seen in CI (9 ms per
    /// item) stay within the 500 ms budget; slower still, no bulk check reaches the timeout.
    #[tokio::test(start_paused = true)]
    async fn a_large_rating_on_a_slow_graph_is_answered_in_order_and_in_time() {
        for (per_item, limit) in [(9, 500), (30, 2_000)] {
            let (world, _, authz) = over(SlowGraph {
                per_item: Duration::from_millis(per_item),
                ..SlowGraph::default()
            });
            let (held, took) = rate_files(&authz, &world, 200).await;
            let expected: Vec<bool> = (0..200).map(|i| i % 2 == 0).collect();
            assert_eq!(held.unwrap(), expected, "{per_item} ms per item");
            assert!(
                took < Duration::from_millis(limit),
                "{per_item} ms: {took:?}"
            );
        }
    }

    /// Wherever the failed or undecided item is, the whole rating is 503, never a denial.
    #[tokio::test(start_paused = true)]
    async fn one_failed_or_undecided_bulk_check_fails_the_whole_rating() {
        for id in [0, 60, 199] {
            let failing = SlowGraph {
                fails_on: Some(id),
                ..SlowGraph::default()
            };
            let undecided = SlowGraph {
                undecided: Some(id),
                ..SlowGraph::default()
            };
            for graph in [failing, undecided] {
                let (world, _, authz) = over(graph);
                let (held, _) = rate_files(&authz, &world, 200).await;
                assert_eq!(
                    held.unwrap_err().code(),
                    ErrorCode::Unavailable,
                    "item {id}"
                );
            }
        }
    }

    /// One rating sends at most `MAX_LANES` bulk checks at a time; many ratings together send
    /// one each plus `EXTRA_LANES`, and give the extra lanes back.
    #[tokio::test(start_paused = true)]
    async fn the_bulk_checks_in_flight_are_bounded() {
        let (world, graph, authz) = over(SlowGraph {
            per_item: Duration::from_millis(1),
            ..SlowGraph::default()
        });
        rate_files(&authz, &world, 400).await.0.unwrap();
        assert_eq!(graph.most_in_flight.load(Ordering::SeqCst), MAX_LANES);

        let ratings = (0..20).map(|_| rate_files(&authz, &world, 400));
        for (held, _) in futures::future::join_all(ratings).await {
            held.unwrap();
        }
        assert_eq!(
            graph.most_in_flight.load(Ordering::SeqCst),
            20 + EXTRA_LANES
        );
        assert_eq!(authz.extra_lanes.available_permits(), EXTRA_LANES);
    }

    /// A graph that drops the last decision of every bulk check.
    #[derive(Debug, Default)]
    struct ShortReplies(FakeRebac);

    #[async_trait]
    impl RebacPort for ShortReplies {
        async fn check(
            &self,
            check: &rustdrive_domain::Check,
        ) -> Result<crate::ports::Decision, crate::ports::RebacError> {
            self.0.check(check).await
        }

        async fn check_bulk(
            &self,
            checks: &BulkCheck,
        ) -> Result<Vec<crate::ports::Decision>, crate::ports::RebacError> {
            let mut decisions = self.0.check_bulk(checks).await?;
            decisions.pop();
            Ok(decisions)
        }

        async fn lookup_resources(
            &self,
            lookup: &rustdrive_domain::Lookup,
            page: &crate::ports::LookupPage,
        ) -> Result<crate::ports::ResourcePage, crate::ports::RebacError> {
            self.0.lookup_resources(lookup, page).await
        }

        async fn write(
            &self,
            batch: &rustdrive_domain::RelationshipBatch,
        ) -> Result<(), crate::ports::RebacError> {
            self.0.write(batch).await
        }
    }

    /// D-2.1: an item the graph left unanswered is undetermined, so 503 and never a denial.
    #[tokio::test]
    async fn a_partial_bulk_reply_is_unavailable_never_a_denial() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let authz = RebacAuthz::new(
            Arc::new(ShortReplies::default()),
            world.uow.clone(),
            world.authz.clone(),
        );
        let alice = world.ctx("alice");
        let unavailable = |err: AppError| assert_eq!(err.code(), ErrorCode::Unavailable);
        unavailable(authz.node_access(&alice, root.id).await.unwrap_err());
        unavailable(authz.nodes_access(&alice, &[root.id]).await.unwrap_err());
        unavailable(authz.drive_access(&alice, drive.id).await.unwrap_err());
    }

    /// Task 2.6: an object of another tenant is refused before the port is called.
    #[tokio::test]
    async fn cross_tenant_objects_never_reach_the_port() {
        let f = fixture();
        let ctx = f.world.ctx("alice");
        let theirs = ObjectRef::file(
            TenantId::from_uuid(Uuid::from_u128(0xB)),
            NodeId::from_uuid(Uuid::from_u128(1)),
        );
        assert_eq!(f.authz.access_to(&ctx, &[theirs]).await.unwrap(), [None]);
        assert!(Relationship::grant(theirs, ShareRole::Viewer, &user(&f.world, "bob")).is_err());
        let (drive, root) = f.world.personal_drive("alice").await;
        let mut other = ctx.clone();
        other.tenant = f.world.other_tenant();
        assert_eq!(f.authz.drive_access(&other, drive.id).await.unwrap(), None);
        assert_eq!(f.authz.node_access(&other, root.id).await.unwrap(), None);
        assert_eq!(f.rebac.calls(), 0, "the port was never called");
        // The caller's own tenant still reaches the port.
        f.authz.drive_access(&ctx, drive.id).await.unwrap();
        assert_eq!(f.rebac.calls(), 1);
    }
}
