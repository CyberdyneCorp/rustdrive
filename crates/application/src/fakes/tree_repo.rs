use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use rustdrive_domain::{
    DriveId, Node, NodeId, NodeName, SubjectId, TenantId, Timestamp, Trash, Version,
};

use super::{FakeTx, paginate};
use crate::error::{AppError, ErrorCode};
use crate::ports::TreeRepo;
use crate::ports::page::{Page, PageCursor, PageRequest};
use crate::ports::tree_repo::{ChildOrder, ChildOrderKey, ChildQuery, DeletedNode, DeletedVersion};

#[derive(Debug, Clone, Default)]
pub struct NodeTable {
    pub nodes: BTreeMap<NodeId, Node>,
    /// Nodes waiting for their virus scan (`nodes.quarantined`).
    pub quarantined: BTreeSet<NodeId>,
    /// Trash roots being deleted in parts (`nodes.purging`).
    pub purging: BTreeSet<NodeId>,
}

impl NodeTable {
    pub(crate) fn find(&self, tenant: TenantId, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id).filter(|n| n.tenant == tenant)
    }

    /// Like [`Self::find`], for a node that is not quarantined.
    fn find_visible(&self, tenant: TenantId, id: NodeId) -> Option<&Node> {
        self.find(tenant, id).filter(|n| self.is_visible(n))
    }

    fn is_visible(&self, node: &Node) -> bool {
        !self.quarantined.contains(&node.id)
    }

    fn children(&self, tenant: TenantId, parent: NodeId) -> impl Iterator<Item = &Node> {
        self.nodes
            .values()
            .filter(move |n| n.tenant == tenant && n.parent == Some(parent))
    }

    /// Every descendant of `id` (excluded), parents before children.
    fn descendants(&self, tenant: TenantId, id: NodeId) -> Vec<Node> {
        let mut out: Vec<Node> = Vec::new();
        let mut frontier = vec![id];
        while let Some(next) = frontier.pop() {
            for child in self.children(tenant, next) {
                frontier.push(child.id);
                out.push(child.clone());
            }
        }
        out.sort_by_key(|n| (n.depth, n.id));
        out
    }

    /// Like the partial unique index: only a live node clashes with its live siblings.
    fn name_taken(&self, node: &Node) -> bool {
        !node.is_trashed()
            && node.parent.is_some_and(|p| {
                self.children(node.tenant, p)
                    .any(|s| s.id != node.id && !s.is_trashed() && s.name == node.name)
            })
    }

    /// Re-computes depth below `id` after it moved to `new_depth`.
    fn set_depths(&mut self, tenant: TenantId, id: NodeId, new_depth: u16) {
        let Some(old) = self.find(tenant, id).map(|n| n.depth) else {
            return;
        };
        let moved: Vec<NodeId> = self.descendants(tenant, id).iter().map(|n| n.id).collect();
        for nid in std::iter::once(id).chain(moved) {
            if let Some(n) = self.nodes.get_mut(&nid) {
                n.depth = n.depth - old + new_depth;
            }
        }
    }
}

fn conflict() -> AppError {
    AppError::new(ErrorCode::NameConflict, "a sibling already has this name")
}

/// A child's place in a listing: what [`compare`] orders by. Its cursor form is
/// `folder|size|updated|id|name`, the name last because it may hold `|`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChildKey {
    folder: bool,
    size: u64,
    updated: Timestamp,
    id: NodeId,
    name: String,
}

impl ChildKey {
    fn of(node: &Node) -> Self {
        Self {
            folder: node.is_folder(),
            size: node.size,
            updated: node.updated_at,
            id: node.id,
            name: node.name.as_str().to_owned(),
        }
    }

    fn cursor(&self) -> PageCursor {
        PageCursor(format!(
            "{}|{}|{}|{}|{}",
            u8::from(self.folder),
            self.size,
            self.updated.unix_timestamp_nanos(),
            self.id.as_uuid(),
            self.name
        ))
    }

    fn parse(cursor: &PageCursor) -> Result<Self, AppError> {
        let bad = || AppError::invalid("the page cursor is malformed");
        let mut parts = cursor.0.splitn(5, '|');
        let mut next = || parts.next().ok_or_else(bad);
        let folder = next()? == "1";
        let size = next()?.parse().map_err(|_| bad())?;
        let nanos: i128 = next()?.parse().map_err(|_| bad())?;
        let updated = Timestamp::from_unix_timestamp_nanos(nanos).map_err(|_| bad())?;
        let id = NodeId::from_uuid(uuid::Uuid::parse_str(next()?).map_err(|_| bad())?);
        let name = next()?.to_owned();
        Ok(Self {
            folder,
            size,
            updated,
            id,
            name,
        })
    }
}

fn compare(a: &ChildKey, b: &ChildKey, order: ChildOrder) -> Ordering {
    let folders = if order.folders_first {
        b.folder.cmp(&a.folder)
    } else {
        Ordering::Equal
    };
    let by_key = match order.key {
        ChildOrderKey::Name => a.name.cmp(&b.name),
        ChildOrderKey::Modified => a.updated.cmp(&b.updated),
        ChildOrderKey::Size => a.size.cmp(&b.size),
    };
    let by_key = if order.descending {
        by_key.reverse()
    } else {
        by_key
    };
    folders.then(by_key).then(a.id.cmp(&b.id))
}

/// One keyset page of `children`: those after the cursor, in `order`.
fn keyset_page(
    mut children: Vec<Node>,
    order: ChildOrder,
    page: &PageRequest,
) -> Result<Page<Node>, AppError> {
    let after = page.after.as_ref().map(ChildKey::parse).transpose()?;
    children.sort_by(|a, b| compare(&ChildKey::of(a), &ChildKey::of(b), order));
    let mut items: Vec<Node> = children
        .into_iter()
        .filter(|n| {
            after
                .as_ref()
                .is_none_or(|k| compare(&ChildKey::of(n), k, order) == Ordering::Greater)
        })
        .take(page.limit_usize() + 1)
        .collect();
    let more = items.len() > page.limit_usize();
    items.truncate(page.limit_usize());
    let next = more
        .then(|| items.last().map(|n| ChildKey::of(n).cursor()))
        .flatten();
    Ok(Page { items, next })
}

#[async_trait]
impl TreeRepo for FakeTx {
    async fn get(&mut self, tenant: TenantId, id: NodeId) -> Result<Option<Node>, AppError> {
        Ok(self.state().tree.find_visible(tenant, id).cloned())
    }

    async fn get_many(&mut self, tenant: TenantId, ids: &[NodeId]) -> Result<Vec<Node>, AppError> {
        let state = self.state();
        Ok(ids
            .iter()
            .filter_map(|id| state.tree.find_visible(tenant, *id).cloned())
            .collect())
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Option<Node>, AppError> {
        self.get(tenant, id).await
    }

    async fn find_child(
        &mut self,
        tenant: TenantId,
        parent: NodeId,
        name: &NodeName,
    ) -> Result<Option<Node>, AppError> {
        let tree = &self.state().tree;
        Ok(tree
            .children(tenant, parent)
            .find(|n| !n.is_trashed() && &n.name == name && tree.is_visible(n))
            .cloned())
    }

    async fn list_children(
        &mut self,
        tenant: TenantId,
        parent: NodeId,
        query: &ChildQuery,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        let tree = &self.state().tree;
        let children: Vec<Node> = tree
            .children(tenant, parent)
            .filter(|n| n.is_trashed() == query.trashed && tree.is_visible(n))
            .cloned()
            .collect();
        keyset_page(children, query.order, page)
    }

    fn child_cursor(&self, _query: &ChildQuery, node: &Node) -> PageCursor {
        ChildKey::of(node).cursor()
    }

    async fn shared_children(
        &mut self,
        tenant: TenantId,
        parent: NodeId,
        user: &SubjectId,
        query: &ChildQuery,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        let state = self.state();
        let shared = state.share_index.shared_with(tenant, user);
        let tree = &state.tree;
        let children: Vec<Node> = tree
            .children(tenant, parent)
            .filter(|n| n.is_trashed() == query.trashed && tree.is_visible(n))
            .filter(|n| shared.contains(&n.id))
            .cloned()
            .collect();
        keyset_page(children, query.order, page)
    }

    async fn shared_drives(
        &mut self,
        tenant: TenantId,
        user: &SubjectId,
    ) -> Result<Vec<DriveId>, AppError> {
        let state = self.state();
        let drives: BTreeSet<DriveId> = state
            .share_index
            .shared_with(tenant, user)
            .into_iter()
            .filter_map(|id| state.tree.find(tenant, id).map(|n| n.drive))
            .collect();
        Ok(drives.into_iter().collect())
    }

    async fn quarantined_among(
        &mut self,
        tenant: TenantId,
        ids: &[NodeId],
    ) -> Result<Vec<NodeId>, AppError> {
        let tree = &self.state().tree;
        Ok(ids
            .iter()
            .filter(|id| tree.find(tenant, **id).is_some() && tree.quarantined.contains(id))
            .copied()
            .collect())
    }

    async fn ancestors(&mut self, tenant: TenantId, id: NodeId) -> Result<Vec<NodeId>, AppError> {
        let tree = &self.state().tree;
        let mut out = Vec::new();
        let mut cursor = tree.find(tenant, id).and_then(|n| n.parent);
        while let Some(parent) = cursor {
            out.push(parent);
            cursor = tree.find(tenant, parent).and_then(|n| n.parent);
        }
        out.reverse();
        Ok(out)
    }

    async fn subtree_height(&mut self, tenant: TenantId, id: NodeId) -> Result<u16, AppError> {
        let tree = &self.state().tree;
        let base = tree.find(tenant, id).ok_or_else(AppError::not_found)?.depth;
        let deepest = tree
            .descendants(tenant, id)
            .iter()
            .map(|n| n.depth)
            .max()
            .unwrap_or(base);
        Ok(deepest - base)
    }

    async fn list_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        let tree = &self.state().tree;
        let mut nodes = tree.descendants(tenant, id);
        nodes.retain(|n| tree.is_visible(n));
        Ok(paginate(nodes, page))
    }

    async fn insert(&mut self, node: &Node) -> Result<(), AppError> {
        let tree = &mut self.state().tree;
        if tree.nodes.contains_key(&node.id) {
            return Err(AppError::conflict("node exists"));
        }
        if tree.name_taken(node) {
            return Err(conflict());
        }
        tree.nodes.insert(node.id, node.clone());
        Ok(())
    }

    async fn update(&mut self, node: &Node) -> Result<(), AppError> {
        let tree = &mut self.state().tree;
        if tree.name_taken(node) {
            return Err(conflict());
        }
        let stored = tree
            .nodes
            .get_mut(&node.id)
            .filter(|n| n.tenant == node.tenant)
            .ok_or_else(AppError::not_found)?;
        let (parent, depth, trash) = (stored.parent, stored.depth, stored.trash.clone());
        *stored = Node {
            parent,
            depth,
            trash,
            ..node.clone()
        };
        Ok(())
    }

    async fn move_subtree(&mut self, node: &Node, parent: NodeId) -> Result<(), AppError> {
        let tree = &mut self.state().tree;
        let target_depth = tree
            .find(node.tenant, parent)
            .ok_or_else(AppError::not_found)?
            .depth;
        let moved = Node {
            parent: Some(parent),
            ..node.clone()
        };
        if tree.name_taken(&moved) {
            return Err(conflict());
        }
        let stored = tree
            .nodes
            .get_mut(&node.id)
            .ok_or_else(AppError::not_found)?;
        stored.parent = Some(parent);
        stored.name = node.name.clone();
        stored.revision = node.revision;
        stored.updated_at = node.updated_at;
        tree.set_depths(node.tenant, node.id, target_depth + 1);
        Ok(())
    }

    async fn trash_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        trash: &Trash,
    ) -> Result<(), AppError> {
        let tree = &mut self.state().tree;
        tree.find(tenant, id).ok_or_else(AppError::not_found)?;
        let ids: Vec<NodeId> = std::iter::once(id)
            .chain(tree.descendants(tenant, id).iter().map(|n| n.id))
            .collect();
        for nid in ids {
            if let Some(n) = tree.nodes.get_mut(&nid).filter(|n| n.trash.is_none()) {
                n.trash = Some(trash.clone());
            }
        }
        Ok(())
    }

    async fn restore_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        parent: NodeId,
        name: &NodeName,
    ) -> Result<(), AppError> {
        let tree = &mut self.state().tree;
        let parent_depth = tree
            .find(tenant, parent)
            .ok_or_else(AppError::not_found)?
            .depth;
        for n in tree.nodes.values_mut() {
            if n.tenant == tenant && n.trash.as_ref().is_some_and(|t| t.root == id) {
                n.trash = None;
            }
        }
        let root = tree.nodes.get_mut(&id).ok_or_else(AppError::not_found)?;
        root.parent = Some(parent);
        root.name = name.clone();
        tree.set_depths(tenant, id, parent_depth + 1);
        Ok(())
    }

    async fn list_trash(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        let mut roots: Vec<Node> = self
            .state()
            .tree
            .nodes
            .values()
            .filter(|n| n.tenant == tenant && n.drive == drive)
            .filter(|n| n.trash.as_ref().is_some_and(|t| t.root == n.id))
            .cloned()
            .collect();
        roots.sort_by(|a, b| trashed_at(b).cmp(&trashed_at(a)).then(a.id.cmp(&b.id)));
        Ok(paginate(roots, page))
    }

    async fn delete_subtree(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Vec<DeletedNode>, AppError> {
        let state = self.state();
        let root = state
            .tree
            .find(tenant, id)
            .ok_or_else(AppError::not_found)?
            .clone();
        let mut doomed = state.tree.descendants(tenant, id);
        doomed.insert(0, root);
        let mut deleted = Vec::with_capacity(doomed.len());
        for node in doomed {
            let versions: Vec<DeletedVersion> = state
                .versions
                .versions
                .values()
                .filter(|v| v.tenant == tenant && v.node == node.id)
                .map(deleted_version)
                .collect();
            state.versions.versions.retain(|_, v| v.node != node.id);
            state
                .stars
                .stars
                .retain(|(t, _, n), _| !(*t == tenant && *n == node.id));
            state.tree.nodes.remove(&node.id);
            state.tree.quarantined.remove(&node.id);
            state.tree.purging.remove(&node.id);
            deleted.push(DeletedNode {
                node: node.id,
                versions,
            });
        }
        Ok(deleted)
    }

    async fn next_delete_part(
        &mut self,
        tenant: TenantId,
        id: NodeId,
        limit: u16,
    ) -> Result<Vec<Node>, AppError> {
        let tree = &self.state().tree;
        let Some(root) = tree.find(tenant, id) else {
            return Ok(Vec::new());
        };
        let mut nodes = tree.descendants(tenant, id);
        nodes.insert(0, root.clone());
        if nodes.len() > usize::from(limit) {
            let has_child = |n: &Node| tree.nodes.values().any(|c| c.parent == Some(n.id));
            nodes.retain(|n| !has_child(n));
        }
        nodes.sort_by(|a, b| b.depth.cmp(&a.depth).then(a.id.cmp(&b.id)));
        nodes.truncate(usize::from(limit));
        Ok(nodes)
    }

    async fn delete_nodes(
        &mut self,
        tenant: TenantId,
        ids: &[NodeId],
    ) -> Result<Vec<DeletedNode>, AppError> {
        let state = self.state();
        let doomed: BTreeSet<NodeId> = ids
            .iter()
            .copied()
            .filter(|id| state.tree.find(tenant, *id).is_some())
            .collect();
        let orphaned = state
            .tree
            .nodes
            .values()
            .any(|n| !doomed.contains(&n.id) && n.parent.is_some_and(|p| doomed.contains(&p)));
        if orphaned {
            return Err(AppError::internal("a deleted node still has a child"));
        }
        let mut deleted = Vec::with_capacity(doomed.len());
        for node in doomed {
            let versions: Vec<DeletedVersion> = state
                .versions
                .versions
                .values()
                .filter(|v| v.tenant == tenant && v.node == node)
                .map(deleted_version)
                .collect();
            state.versions.versions.retain(|_, v| v.node != node);
            state
                .stars
                .stars
                .retain(|(t, _, n), _| !(*t == tenant && *n == node));
            state.tree.nodes.remove(&node);
            state.tree.quarantined.remove(&node);
            state.tree.purging.remove(&node);
            deleted.push(DeletedNode { node, versions });
        }
        Ok(deleted)
    }

    async fn trash_roots_within(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Vec<Node>, AppError> {
        Ok(self
            .state()
            .tree
            .descendants(tenant, id)
            .into_iter()
            .filter(|n| n.trash.as_ref().is_some_and(|t| t.root == n.id))
            .collect())
    }

    async fn mark_purging(&mut self, tenant: TenantId, id: NodeId) -> Result<(), AppError> {
        let tree = &mut self.state().tree;
        let node = tree.find(tenant, id).ok_or_else(AppError::not_found)?;
        if !node.is_trashed() {
            return Err(AppError::internal(
                "only a trashed node is deleted in parts",
            ));
        }
        tree.purging.insert(id);
        Ok(())
    }

    async fn is_purging(&mut self, tenant: TenantId, id: NodeId) -> Result<bool, AppError> {
        let tree = &self.state().tree;
        Ok(tree.find(tenant, id).is_some() && tree.purging.contains(&id))
    }

    async fn purging_in_trash_item(
        &mut self,
        tenant: TenantId,
        root: NodeId,
    ) -> Result<bool, AppError> {
        let tree = &self.state().tree;
        Ok(tree
            .purging
            .iter()
            .filter_map(|id| tree.find(tenant, *id))
            .any(|n| n.trash.as_ref().is_some_and(|t| t.root == root)))
    }

    async fn trash_roots_before(
        &mut self,
        cutoff: Timestamp,
        limit: u16,
    ) -> Result<Vec<(TenantId, NodeId)>, AppError> {
        let tree = &self.state().tree;
        let purging = tree.purging.iter().filter_map(|id| tree.nodes.get(id));
        let mut expired: Vec<&Node> = tree
            .nodes
            .values()
            .filter(|n| !tree.purging.contains(&n.id))
            .filter(|n| {
                n.trash
                    .as_ref()
                    .is_some_and(|t| t.root == n.id && t.at < cutoff)
            })
            .collect();
        expired.sort_by_key(|n| n.trash.as_ref().map(|t| t.at));
        Ok(purging
            .chain(expired)
            .take(usize::from(limit))
            .map(|n| (n.tenant, n.id))
            .collect())
    }

    async fn quarantine(&mut self, tenant: TenantId, id: NodeId) -> Result<(), AppError> {
        let tree = &mut self.state().tree;
        tree.find(tenant, id).ok_or_else(AppError::not_found)?;
        tree.quarantined.insert(id);
        Ok(())
    }

    async fn get_quarantined_for_update(
        &mut self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Option<Node>, AppError> {
        let tree = &self.state().tree;
        Ok(tree
            .find(tenant, id)
            .filter(|n| !tree.is_visible(n))
            .cloned())
    }

    async fn release_quarantine(&mut self, tenant: TenantId, id: NodeId) -> Result<(), AppError> {
        let tree = &mut self.state().tree;
        tree.find(tenant, id).ok_or_else(AppError::not_found)?;
        tree.quarantined.remove(&id);
        Ok(())
    }

    async fn quarantined_before(
        &mut self,
        cutoff: Timestamp,
        limit: u16,
    ) -> Result<Vec<(TenantId, NodeId)>, AppError> {
        let tree = &self.state().tree;
        let mut stale: Vec<&Node> = tree
            .quarantined
            .iter()
            .filter_map(|id| tree.nodes.get(id))
            .filter(|n| n.created_at < cutoff)
            .collect();
        stale.sort_by_key(|n| (n.created_at, n.id));
        Ok(stale
            .into_iter()
            .take(usize::from(limit))
            .map(|n| (n.tenant, n.id))
            .collect())
    }
}

fn trashed_at(n: &Node) -> Option<Timestamp> {
    n.trash.as_ref().map(|t| t.at)
}

fn deleted_version(version: &Version) -> DeletedVersion {
    DeletedVersion {
        blob: version.blob,
        size: version.size,
        created_by: version.created_by.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeWorld;
    use crate::uow::UnitOfWork;
    use rustdrive_domain::{DepthLimit, NewNode, NodeKind, SubjectId};
    use uuid::Uuid;

    fn child(parent: &Node, id: u128, kind: NodeKind, name: &str) -> Node {
        let new = NewNode {
            id: NodeId::from_uuid(Uuid::from_u128(id)),
            kind,
            name: NodeName::parse(name).unwrap(),
            created_by: SubjectId::new("alice"),
            at: parent.created_at,
        };
        Node::child_of(parent, new, DepthLimit::DEFAULT).unwrap()
    }

    #[tokio::test]
    async fn listing_puts_folders_first_then_sorts_by_name() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let mut tx = world.uow.begin().await.unwrap();
        for (i, (kind, name)) in [
            (NodeKind::File, "b.txt"),
            (NodeKind::Folder, "Zeta"),
            (NodeKind::File, "a.txt"),
            (NodeKind::Folder, "Alpha"),
        ]
        .into_iter()
        .enumerate()
        {
            tx.tree()
                .insert(&child(&root, 100 + i as u128, kind, name))
                .await
                .unwrap();
        }
        let page = tx
            .tree()
            .list_children(
                world.tenant(),
                root.id,
                &ChildQuery::default(),
                &PageRequest::first(10),
            )
            .await
            .unwrap();
        let names: Vec<_> = page.items.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "Zeta", "a.txt", "b.txt"]);
    }

    #[tokio::test]
    async fn moving_recomputes_subtree_depths_and_height() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let t = world.tenant();
        let a = child(&root, 1, NodeKind::Folder, "a");
        let b = child(&a, 2, NodeKind::Folder, "b");
        let c = child(&b, 3, NodeKind::File, "c");
        let other = child(&root, 4, NodeKind::Folder, "other");
        let mut tx = world.uow.begin().await.unwrap();
        for n in [&a, &b, &c, &other] {
            tx.tree().insert(n).await.unwrap();
        }
        assert_eq!(tx.tree().subtree_height(t, a.id).await.unwrap(), 2);
        tx.tree().move_subtree(&a, other.id).await.unwrap();
        let moved_c = tx.tree().get(t, c.id).await.unwrap().unwrap();
        assert_eq!(moved_c.depth, 4);
        assert_eq!(
            tx.tree().ancestors(t, c.id).await.unwrap(),
            vec![root.id, other.id, a.id, b.id]
        );
    }

    #[tokio::test]
    async fn trash_and_restore_follow_the_trash_root() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let t = world.tenant();
        let a = child(&root, 1, NodeKind::Folder, "a");
        let b = child(&a, 2, NodeKind::File, "b");
        let mut tx = world.uow.begin().await.unwrap();
        tx.tree().insert(&a).await.unwrap();
        tx.tree().insert(&b).await.unwrap();
        let trash = Trash {
            at: a.created_at,
            by: SubjectId::new("alice"),
            root: a.id,
        };
        tx.tree().trash_subtree(t, a.id, &trash).await.unwrap();
        let listed = tx
            .tree()
            .list_trash(t, drive.id, &PageRequest::first(10))
            .await
            .unwrap();
        assert_eq!(listed.items.len(), 1, "only the trash root is listed");
        let name = NodeName::parse("a (1)").unwrap();
        tx.tree()
            .restore_subtree(t, a.id, root.id, &name)
            .await
            .unwrap();
        let b_back = tx.tree().get(t, b.id).await.unwrap().unwrap();
        assert!(!b_back.is_trashed());
        assert_eq!(tx.tree().get(t, a.id).await.unwrap().unwrap().name, name);
    }

    #[tokio::test]
    async fn sibling_name_clash_is_a_name_conflict() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let mut tx = world.uow.begin().await.unwrap();
        tx.tree()
            .insert(&child(&root, 1, NodeKind::Folder, "a"))
            .await
            .unwrap();
        let err = tx
            .tree()
            .insert(&child(&root, 2, NodeKind::File, "a"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NameConflict);
    }

    #[tokio::test]
    async fn a_quarantined_node_is_hidden_until_released() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let t = world.tenant();
        let a = child(&root, 1, NodeKind::Folder, "a");
        let f = child(&a, 2, NodeKind::File, "f");
        let mut tx = world.uow.begin().await.unwrap();
        tx.tree().insert(&a).await.unwrap();
        tx.tree().insert(&f).await.unwrap();
        tx.tree().quarantine(t, f.id).await.unwrap();

        let tree = tx.tree();
        assert!(tree.get(t, f.id).await.unwrap().is_none());
        assert!(tree.get_for_update(t, f.id).await.unwrap().is_none());
        assert!(tree.find_child(t, a.id, &f.name).await.unwrap().is_none());
        let query = ChildQuery::default();
        let first = PageRequest::first(10);
        let listed = tree.list_children(t, a.id, &query, &first).await.unwrap();
        assert_eq!(listed.items.len(), 0);
        let subtree = tree.list_subtree(t, root.id, &first).await.unwrap();
        assert_eq!(
            subtree.items.iter().map(|n| n.id).collect::<Vec<_>>(),
            [a.id]
        );
        let held = tree.get_quarantined_for_update(t, f.id).await.unwrap();
        assert_eq!(held.map(|n| n.id), Some(f.id));
        // Another tenant's ID is never someone's quarantined node.
        let other = world.other_tenant();
        assert!(
            tree.get_quarantined_for_update(other, f.id)
                .await
                .unwrap()
                .is_none()
        );

        tree.release_quarantine(t, f.id).await.unwrap();
        assert!(tree.get(t, f.id).await.unwrap().is_some());
        assert!(
            tree.get_quarantined_for_update(t, f.id)
                .await
                .unwrap()
                .is_none()
        );
        let listed = tree.list_children(t, a.id, &query, &first).await.unwrap();
        assert_eq!(listed.items.len(), 1);
    }
}
