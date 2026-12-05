//! The file tree: create, get, list, rename, move, copy, star, trash, restore, delete, the trash
//! retention purge, and `ensure_path` for path-based interfaces (decision A6).
//!
//! Every operation checks access before it begins its transaction (decision A15: 404 when the
//! caller cannot read the target, 403 when they can but lack the access), enforces the domain
//! tree invariants (unique live sibling names, no cycles, the nesting limit counted with the
//! subtree height), and appends exactly one event per change in the same transaction, so a
//! rolled-back change leaves no event.

mod copy;
mod create;
mod delete;
mod ensure_path;
mod purge;
mod read;
mod trash;
mod update;

#[cfg(test)]
mod testing;

pub use copy::{CopyNode, copy_node};
pub use create::{CreateFolder, CreateNode, NewKind, create_folder, create_node};
pub use delete::{delete_node, empty_trash};
pub use ensure_path::{EnsurePath, ensure_path};
pub use purge::TrashPurge;
pub use read::{ListChildren, get_node, list_children, list_trash};
pub use trash::{restore_node, trash_node};
pub use update::{UpdateNode, update_node};

use std::collections::HashSet;

use rustdrive_domain::{
    DomainError, DriveId, Node, NodeId, NodeKind, NodeName, RelationshipOp, TenantId,
};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::tuples::{enqueue, parent_of, reparent};
use crate::ports::page::PageRequest;
use crate::ports::tree_repo::{ChildQuery, DeletedNode};
use crate::uow::Tx;

/// A node as the caller sees it: with their own star.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeView {
    pub node: Node,
    /// Starred by the caller (stars are per user).
    pub starred: bool,
}

/// Longest accepted description, in bytes.
pub const MAX_DESCRIPTION_BYTES: usize = 4096;

/// Items read per page when a use case walks a whole listing.
const WALK_PAGE: u16 = 500;

/// The node, locked for the rest of the transaction; `not_found` if it does not exist.
async fn lock_node(tx: &mut dyn Tx, tenant: TenantId, id: NodeId) -> Result<Node, AppError> {
    tx.tree()
        .get_for_update(tenant, id)
        .await?
        .ok_or_else(AppError::not_found)
}

/// The node as it is now in the transaction.
async fn reload(tx: &mut dyn Tx, tenant: TenantId, id: NodeId) -> Result<Node, AppError> {
    tx.tree()
        .get(tenant, id)
        .await?
        .ok_or_else(AppError::not_found)
}

/// Fails with `name_conflict` if a live child of `parent` other than `except` is named `name`.
async fn ensure_name_free(
    tx: &mut dyn Tx,
    tenant: TenantId,
    parent: NodeId,
    name: &NodeName,
    except: Option<NodeId>,
) -> Result<(), AppError> {
    match tx.tree().find_child(tenant, parent, name).await? {
        Some(other) if Some(other.id) != except => Err(DomainError::NameConflict.into()),
        _ => Ok(()),
    }
}

/// `name`, or the first `"name (n)"` free among the live children of `parent`. Files keep
/// their extension last.
async fn free_name(
    tx: &mut dyn Tx,
    tenant: TenantId,
    parent: NodeId,
    name: &NodeName,
    kind: NodeKind,
) -> Result<NodeName, AppError> {
    if tx.tree().find_child(tenant, parent, name).await?.is_none() {
        return Ok(name.clone());
    }
    let taken: HashSet<NodeName> = list_all(tx, tenant, Listing::Children(parent))
        .await?
        .into_iter()
        .map(|n| n.name)
        .collect();
    Ok(name.first_free(kind == NodeKind::File, |n| taken.contains(n)))
}

/// A listing a use case reads in full.
#[derive(Debug, Clone, Copy)]
enum Listing {
    /// Live children of a folder.
    Children(NodeId),
    /// The subtree under a node, parents before children.
    Subtree(NodeId),
    /// Trash roots of a drive.
    Trash(DriveId),
}

/// Every node of `listing`, page by page.
async fn list_all(
    tx: &mut dyn Tx,
    tenant: TenantId,
    listing: Listing,
) -> Result<Vec<Node>, AppError> {
    let mut nodes = Vec::new();
    let mut page = PageRequest::first(WALK_PAGE);
    loop {
        let tree = tx.tree();
        let listed = match listing {
            Listing::Children(parent) => {
                let query = ChildQuery::default();
                tree.list_children(tenant, parent, &query, &page).await?
            }
            Listing::Subtree(id) => tree.list_subtree(tenant, id, &page).await?,
            Listing::Trash(drive) => tree.list_trash(tenant, drive, &page).await?,
        };
        nodes.extend(listed.items);
        match listed.next {
            Some(cursor) => page = PageRequest::after(cursor, WALK_PAGE),
            None => return Ok(nodes),
        }
    }
}

/// The subtree under `id` (excluded), parents before children.
pub(crate) async fn subtree_nodes(
    tx: &mut dyn Tx,
    tenant: TenantId,
    id: NodeId,
) -> Result<Vec<Node>, AppError> {
    list_all(tx, tenant, Listing::Subtree(id)).await
}

/// Deletes `id` and its subtree for good and releases one blob reference per deleted
/// version. Returns how many nodes were deleted.
///
/// Items inside the subtree that were trashed on their own (before their folder) are trash
/// roots the user still sees in the trash: they move, still trashed, to the drive root
/// instead of dying with the folder, so restoring them later lands at the root (decision A13).
///
/// The deleted nodes' `parent` relationships are deleted through the outbox.
pub(crate) async fn remove_subtree(
    tx: &mut dyn Tx,
    tenant: TenantId,
    id: NodeId,
) -> Result<usize, AppError> {
    let removed = delete_subtree_rows(tx, tenant, id).await?;
    let parents = removed
        .iter()
        .map(parent_of)
        .collect::<Result<Vec<_>, _>>()?;
    enqueue(
        tx,
        parents.into_iter().map(RelationshipOp::Delete).collect(),
    )
    .await?;
    Ok(removed.len())
}

/// [`remove_subtree`] without the graph: returns the deleted nodes, whose `parent`
/// relationships the caller deletes (a compensation inverts the batches that wrote them).
pub(crate) async fn delete_subtree_rows(
    tx: &mut dyn Tx,
    tenant: TenantId,
    id: NodeId,
) -> Result<Vec<Node>, AppError> {
    let mut nodes = subtree_nodes(tx, tenant, id).await?;
    rescue_trash_roots(tx, tenant, &nodes).await?;
    nodes.extend(tx.tree().get(tenant, id).await?);
    let deleted: Vec<DeletedNode> = tx.tree().delete_subtree(tenant, id).await?;
    for blob in deleted.iter().flat_map(|d| &d.blobs) {
        tx.blobs().add_refs(tenant, *blob, -1).await?;
    }
    let gone: HashSet<NodeId> = deleted.iter().map(|d| d.node).collect();
    nodes.retain(|n| gone.contains(&n.id));
    Ok(nodes)
}

/// The root folder of `drive`.
async fn drive_root(tx: &mut dyn Tx, tenant: TenantId, drive: DriveId) -> Result<NodeId, AppError> {
    tx.drives()
        .get(tenant, drive)
        .await?
        .map(|d| d.root)
        .ok_or_else(|| AppError::internal("a node's drive is missing"))
}

/// Moves every separate trash root of `subtree` (a subtree, parents before children) to the
/// drive root, keeping it trashed. A nested root moves out of its moved parent. Their
/// `parent` rewrites go through the outbox and the relay delivers them.
async fn rescue_trash_roots(
    tx: &mut dyn Tx,
    tenant: TenantId,
    subtree: &[Node],
) -> Result<(), AppError> {
    let roots: Vec<&Node> = subtree
        .iter()
        .filter(|n| n.trash.as_ref().is_some_and(|t| t.root == n.id))
        .collect();
    let Some(first) = roots.first() else {
        return Ok(());
    };
    let drive_root = drive_root(tx, tenant, first.drive).await?;
    for node in roots {
        tx.tree().move_subtree(node, drive_root).await?;
        if let Some(old) = node.parent {
            let moved = Node {
                parent: Some(drive_root),
                ..node.clone()
            };
            enqueue(tx, reparent(&moved, old)?).await?;
        }
    }
    Ok(())
}

/// Pairs each node with the caller's star.
pub(crate) async fn with_stars(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    nodes: Vec<Node>,
) -> Result<Vec<NodeView>, AppError> {
    let ids: Vec<NodeId> = nodes.iter().map(|n| n.id).collect();
    let starred = tx
        .stars()
        .starred_among(ctx.tenant, &ctx.subject, &ids)
        .await?;
    Ok(nodes
        .into_iter()
        .map(|node| NodeView {
            starred: starred.contains(&node.id),
            node,
        })
        .collect())
}

async fn view(tx: &mut dyn Tx, ctx: &RequestContext, node: Node) -> Result<NodeView, AppError> {
    let starred = !tx
        .stars()
        .starred_among(ctx.tenant, &ctx.subject, &[node.id])
        .await?
        .is_empty();
    Ok(NodeView { node, starred })
}

/// A description as stored: `None` for an empty one; `invalid_request` when too long.
fn description(raw: Option<String>) -> Result<Option<String>, AppError> {
    match raw {
        Some(text) if text.len() > MAX_DESCRIPTION_BYTES => Err(AppError::invalid(format!(
            "the description must be at most {MAX_DESCRIPTION_BYTES} bytes"
        ))),
        Some(text) if text.is_empty() => Ok(None),
        other => Ok(other),
    }
}
