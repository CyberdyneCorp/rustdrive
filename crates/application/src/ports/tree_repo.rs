//! The file tree. Reached through [`crate::uow::Tx::tree`].
//!
//! Invariants live in the domain (`rustdrive_domain::tree`); the repository also enforces
//! sibling-name uniqueness with a unique index and reports a violation as `name_conflict`, so a
//! race between two creates cannot slip through.

use async_trait::async_trait;
use rustdrive_domain::{
    BlobId, DriveId, Node, NodeId, NodeName, SubjectId, TenantId, Timestamp, Trash,
};

use crate::error::AppError;
use crate::ports::page::{Page, PageCursor, PageRequest};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChildOrderKey {
    #[default]
    Name,
    Modified,
    Size,
}

/// How to order a folder listing. Ties break on node ID, so pages are stable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildOrder {
    pub key: ChildOrderKey,
    pub descending: bool,
    /// Folders (and shortcuts to folders do not count) before files.
    pub folders_first: bool,
}

impl Default for ChildOrder {
    fn default() -> Self {
        Self {
            key: ChildOrderKey::Name,
            descending: false,
            folders_first: true,
        }
    }
}

/// What a folder listing returns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChildQuery {
    pub order: ChildOrder,
    /// List trashed children instead of live ones.
    pub trashed: bool,
}

/// A node removed for good, with what the caller must release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedNode {
    pub node: NodeId,
    /// One entry per deleted version; the caller releases each through
    /// [`crate::content::release_versions`] (its blob reference and its bytes).
    pub versions: Vec<DeletedVersion>,
}

/// A version deleted with its node: its blob, its logical size and its creator, whose usage
/// it counted against (quotas Q8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedVersion {
    pub blob: BlobId,
    pub size: u64,
    pub created_by: SubjectId,
}

/// The tree of live, scanned nodes.
///
/// Quarantine (decision B9): a node waiting for its virus scan does not exist for
/// [`Self::get`], [`Self::get_many`], [`Self::get_for_update`], [`Self::find_child`],
/// [`Self::list_children`], [`Self::shared_children`] and [`Self::list_subtree`], so every use
/// case answers 404 for it, listings and copies skip it, and an upload of the same name gets
/// `name_conflict` from the sibling-name index instead of a new version of it. Only the
/// `virus_scan` job and the quarantine sweep read it, through
/// [`Self::get_quarantined_for_update`] and [`Self::quarantined_before`]; the change feed asks
/// [`Self::quarantined_among`] to hide its events. Moves, trash and deletes of an ancestor
/// carry it along like any other descendant.
///
/// So [`Self::find_child`] answering `None` does not mean the name is free: code that picks a
/// collision-free name (e.g. `report (1).pdf`) must treat `name_conflict` from
/// [`Self::insert`] as taken and try the next candidate, not rely on `find_child` alone.
#[async_trait]
pub trait TreeRepo: Send {
    async fn get(&mut self, tenant: TenantId, id: NodeId) -> Result<Option<Node>, AppError>;

    /// [`Self::get`] for each of `ids` in one query: the nodes found, in no particular order.
    async fn get_many(&mut self, tenant: TenantId, ids: &[NodeId]) -> Result<Vec<Node>, AppError>;

    /// Like [`Self::get`], and locks the row until the transaction ends (`SELECT ... FOR UPDATE`).
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Option<Node>, AppError>;

    /// The non-trashed child of `parent` named `name`.
    async fn find_child(
        &mut self,
        tenant: TenantId,
        parent: NodeId,
        name: &NodeName,
    ) -> Result<Option<Node>, AppError>;

    async fn list_children(
        &mut self,
        tenant: TenantId,
        parent: NodeId,
        query: &ChildQuery,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError>;

    /// The position of `node` in a [`Self::list_children`] listing of `query`: a page read
    /// after it starts with the child that follows `node`. Filtered listings continue right
    /// after the last child they checked with it.
    fn child_cursor(&self, query: &ChildQuery, node: &Node) -> PageCursor;

    /// Like [`Self::list_children`], restricted to the children that carry a direct grant (a
    /// `share_index` row) to user `user`, to any group or to the organization, with the same
    /// order and cursors. A caller who cannot read `parent` can read only such children, so the
    /// filtered listing reads its candidates here: the cost follows the grants, not the size of
    /// the folder.
    async fn shared_children(
        &mut self,
        tenant: TenantId,
        parent: NodeId,
        user: &SubjectId,
        query: &ChildQuery,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError>;

    /// The drives holding a node that carries a direct grant (a `share_index` row) to user
    /// `user`, to any group or to the organization: with the drives the caller reads, every
    /// drive whose events the caller may see (change feed).
    async fn shared_drives(
        &mut self,
        tenant: TenantId,
        user: &SubjectId,
    ) -> Result<Vec<DriveId>, AppError>;

    /// The quarantined nodes among `ids` (decision B9).
    async fn quarantined_among(
        &mut self,
        tenant: TenantId,
        ids: &[NodeId],
    ) -> Result<Vec<NodeId>, AppError>;

    /// Ancestors of `id`, drive root first, `id` itself excluded.
    async fn ancestors(&mut self, tenant: TenantId, id: NodeId) -> Result<Vec<NodeId>, AppError>;

    /// Levels below `id` in its subtree: 0 for a file or an empty folder.
    async fn subtree_height(&mut self, tenant: TenantId, id: NodeId) -> Result<u16, AppError>;

    /// The subtree under `id` (excluded), parents before children, for copies.
    async fn list_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError>;

    /// Inserts a node. A clash with a non-trashed sibling's name fails with `name_conflict`.
    async fn insert(&mut self, node: &Node) -> Result<(), AppError>;

    /// Writes the node's own mutable state: name, description, confidential flag, MIME type,
    /// size, current version, revision and `updated_at`. Placement and trash state change only
    /// through the methods below.
    async fn update(&mut self, node: &Node) -> Result<(), AppError>;

    /// Moves `node` (already validated with `rustdrive_domain::Placement`) under `parent`,
    /// renaming it to `node.name`, and re-computes depth and path for its whole subtree.
    async fn move_subtree(&mut self, node: &Node, parent: NodeId) -> Result<(), AppError>;

    /// Puts `id` and its live descendants in the trash with `trash` (whose `root` is `id`).
    async fn trash_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        trash: &Trash,
    ) -> Result<(), AppError>;

    /// Takes every node trashed together with root `id` out of the trash, renaming `id` to
    /// `name` (the caller picks a free one) and moving it under `parent`.
    async fn restore_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        parent: NodeId,
        name: &NodeName,
    ) -> Result<(), AppError>;

    /// Trash roots of a drive (what the trash view lists), newest first.
    async fn list_trash(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError>;

    /// Deletes `id`, its subtree, their versions and stars. Returns what was deleted.
    async fn delete_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Vec<DeletedNode>, AppError>;

    /// The next part of a batched delete of the subtree of `id` (phase 9, L16), locked until
    /// the transaction ends, quarantined nodes included: the whole subtree, deepest first and
    /// `id` last, when it has at most `limit` nodes; otherwise up to `limit` nodes without a
    /// child (leaves), which never includes `id`. Either list is closed under descendants, so
    /// deleting it leaves no child without its parent. What it reads is bounded by about
    /// `limit` nodes, not by the subtree.
    async fn next_delete_part(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        limit: u16,
    ) -> Result<Vec<Node>, AppError>;

    /// Deletes exactly `ids`, their versions and stars. Returns what was deleted. A node whose
    /// child is not among `ids` cannot be deleted (the parent key refuses the statement).
    async fn delete_nodes(
        &mut self,
        tenant: TenantId,
        ids: &[NodeId],
    ) -> Result<Vec<DeletedNode>, AppError>;

    /// The nodes strictly inside the subtree of `id` that were trashed on their own (trash
    /// roots other than `id`), parents before children.
    async fn trash_roots_within(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Vec<Node>, AppError>;

    /// Marks trashed node `id` as being deleted for good in parts (phase 9, L16): from now on
    /// restoring it, or the trash root it was trashed with, is refused, and the retention purge
    /// finishes it whatever its age. A live node cannot be marked (an internal error).
    async fn mark_purging(&mut self, tenant: TenantId, id: NodeId) -> Result<(), AppError>;

    /// Whether `id` was marked with [`Self::mark_purging`].
    async fn is_purging(&mut self, tenant: TenantId, id: NodeId) -> Result<bool, AppError>;

    /// Whether a node trashed with trash root `root` (`root` included) is marked with
    /// [`Self::mark_purging`]: `root` cannot be restored while one is.
    async fn purging_in_trash_item(
        &mut self,
        tenant: TenantId,
        root: NodeId,
    ) -> Result<bool, AppError>;

    /// Every node being deleted in parts ([`Self::mark_purging`]) whatever its age, then trash
    /// roots trashed before `cutoff`, oldest first, at most `limit` in all, in any tenant: the
    /// retention purge singleton's work list. One of the two cross-tenant reads of this port,
    /// with [`Self::quarantined_before`].
    async fn trash_roots_before(
        &mut self,
        cutoff: Timestamp,
        limit: u16,
    ) -> Result<Vec<(TenantId, NodeId)>, AppError>;

    /// Hides `id` until its virus scan passes. A file-request upload calls it in the
    /// transaction that inserts the node, next to enqueueing the `virus_scan` job. Only there:
    /// listings may read a replica (phase 7, S7), which replays whole transactions, so a node
    /// that is quarantined is hidden in every state the replica can show. Quarantining a node
    /// that was already visible would leave it listed on a lagging replica.
    async fn quarantine(&mut self, tenant: TenantId, id: NodeId) -> Result<(), AppError>;

    /// The node while it is quarantined, locked until the transaction ends; `None` once it was
    /// released or deleted. For the `virus_scan` job only.
    async fn get_quarantined_for_update(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Option<Node>, AppError>;

    /// Makes a quarantined node visible.
    async fn release_quarantine(&mut self, tenant: TenantId, id: NodeId) -> Result<(), AppError>;

    /// Nodes still quarantined that were created before `cutoff`, in any tenant, oldest
    /// first: the quarantine sweep's work list (a node is quarantined when it is created).
    async fn quarantined_before(
        &mut self,
        cutoff: Timestamp,
        limit: u16,
    ) -> Result<Vec<(TenantId, NodeId)>, AppError>;
}
