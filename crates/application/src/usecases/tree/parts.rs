//! Large deletes in parts (phase 9, L16, task 8.5).
//!
//! A permanent delete, an empty-trash and the retention purge remove a subtree at most
//! `Settings::delete_part_nodes` nodes per transaction, so none of them holds the tenant gate
//! for as long as the whole delete runs and an online move's fence gets the gate between two
//! parts. A part deletes nodes without a child (leaves first; the whole rest, deepest first,
//! once it fits in one part): every committed state is a consistent tree, with no child left
//! without its parent, the deleted versions' blob references released and their `parent`
//! relationships deleted through the outbox. Each part appends its own audited `file.deleted`
//! naming the top of the delete, with the nodes it removed, and `partial: true` until the part
//! that deletes the top.
//!
//! A top that one part does not finish is marked `purging` in that part's transaction (a live
//! top is trashed first, as `trash_node` would): restoring it, or the item it was trashed
//! with, is refused from then on, so a half-deleted tree never comes back, and if the delete
//! stops between two parts (a crash, a lost connection) it stays in the trash and the
//! `trash.purge` singleton finishes it on its next run, whatever its age.
//!
//! Each part asks the deletion gate about the whole subtree first (retention R5): content kept by
//! a hold refuses the first part, so nothing is deleted, and a hold placed between two parts
//! stops the delete there, with what is left preserved and still purging.

use rustdrive_domain::{
    Deletion, EventKind, LevelPolicy, NewEvent, Node, NodeId, RelationshipOp, SubjectId, TenantId,
    Timestamp, Trash,
};

use super::rescue_trash_roots;
use crate::content::release_versions;
use crate::error::AppError;
use crate::outbox::tuples::{enqueue, parent_of};
use crate::ports::DeletionScope;
use crate::ports::tree_repo::DeletedVersion;
use crate::quota::Meter;
use crate::retention::{DeletionLock, Mover, lock_deletions};
use crate::uow::{Tx, UnitOfWork};

/// What one part removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Part {
    /// Nodes deleted by the part.
    pub removed: usize,
    /// The part deleted the top: the delete is complete.
    pub done: bool,
}

/// Who deletes, why, and how much per part.
#[derive(Debug, Clone)]
pub(crate) struct Deleter {
    /// The caller; `None` for the retention purge.
    pub actor: Option<SubjectId>,
    /// The quota level policy: freed bytes may clear a level (Q13).
    pub levels: LevelPolicy,
    /// The events' `reason`, if any.
    pub reason: Option<&'static str>,
    /// Nodes per part (at least 1).
    pub limit: u16,
    /// When a live node deleted in parts is trashed.
    pub now: Timestamp,
}

impl Deleter {
    /// A deletion somebody asked for, or the purge's own.
    fn deletion(&self) -> Deletion {
        match self.actor {
            Some(_) => Deletion::Requested,
            None => Deletion::Automatic,
        }
    }

    /// Deletes the next part of `top`'s subtree in `tx`, which holds the deletion `lock` and
    /// `top` locked, appends the part's event and commits. Fails with `retained`, deleting
    /// nothing, when anything in the subtree is kept. The first part moves the items trashed on their own inside
    /// `top` to the drive root (decision A13); if it does not finish the delete it marks `top`
    /// purging, trashing it first when it is live.
    pub(crate) async fn commit_part(
        &self,
        mut tx: Box<dyn Tx>,
        lock: &DeletionLock,
        top: &Node,
    ) -> Result<Part, AppError> {
        let subtree = DeletionScope::Subtree(top.id);
        lock.ensure_deletable(tx.as_mut(), subtree, self.deletion())
            .await?;
        // A later part: `top` is trashed, so nothing inside it was trashed on its own since.
        let resumed = tx.tree().is_purging(top.tenant, top.id).await?;
        if !resumed {
            let nested = tx.tree().trash_roots_within(top.tenant, top.id).await?;
            let mover = Mover {
                by: self.actor.as_ref(),
                at: self.now,
            };
            rescue_trash_roots(tx.as_mut(), lock, &nested, mover).await?;
        }
        let meter = Meter::new(&self.levels, self.actor.as_ref(), self.now);
        let limit = self.limit.max(1);
        let part = remove_part(tx.as_mut(), meter, top.tenant, top.id, limit).await?;
        if !part.done && !resumed {
            self.mark_purging(tx.as_mut(), top).await?;
        }
        let mut event = NewEvent::new(top.tenant, EventKind::FileDeleted, self.actor.clone())
            .node(top)
            .field("name", top.name.as_str())
            .field("nodes", part.removed);
        if !part.done {
            event = event.field("partial", true);
        }
        if let Some(reason) = self.reason {
            event = event.field("reason", reason);
        }
        tx.events().append(&event).await?;
        tx.commit().await?;
        Ok(part)
    }

    /// Deletes trash root `id` (with its subtree) part by part. Returns the nodes removed, or
    /// `None` when `id` is gone or no longer a trash root of its own (restored meanwhile).
    /// Fails with `retained` when something in it is kept.
    pub(crate) async fn delete_trash_root(
        &self,
        uow: &dyn UnitOfWork,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<Option<usize>, AppError> {
        let mut tx = uow.begin().await?;
        let lock = lock_deletions(tx.as_mut(), tenant).await?;
        let Some(node) = tx.tree().get_for_update(tenant, id).await? else {
            return Ok(None);
        };
        if !is_own_trash_root(&node) {
            return Ok(None);
        }
        let part = self.commit_part(tx, &lock, &node).await?;
        let rest = if part.done {
            0
        } else {
            self.finish(uow, tenant, id).await?
        };
        Ok(Some(part.removed + rest))
    }

    /// Runs the remaining parts of `top`, which an earlier part marked purging, until it is
    /// gone. Returns the nodes removed. `top` may be a node trashed with its folder.
    pub(crate) async fn finish(
        &self,
        uow: &dyn UnitOfWork,
        tenant: TenantId,
        top: NodeId,
    ) -> Result<usize, AppError> {
        let mut removed = 0;
        loop {
            let mut tx = uow.begin().await?;
            let lock = lock_deletions(tx.as_mut(), tenant).await?;
            let Some(node) = tx.tree().get_for_update(tenant, top).await? else {
                return Ok(removed);
            };
            if !tx.tree().is_purging(tenant, top).await? {
                return Ok(removed);
            }
            let part = self.commit_part(tx, &lock, &node).await?;
            removed += part.removed;
            if part.done {
                return Ok(removed);
            }
        }
    }

    /// Marks `top` purging. A live `top` is trashed first, with what is left of its subtree,
    /// and touched as `trash_node` does; that trash is one statement over the subtree, as long
    /// as trashing the folder would be (design L16 lists it).
    async fn mark_purging(&self, tx: &mut dyn Tx, top: &Node) -> Result<(), AppError> {
        if !top.is_trashed() {
            let by = self
                .actor
                .clone()
                .ok_or_else(|| AppError::internal("a live node is deleted without an actor"))?;
            let trash = Trash {
                at: self.now,
                by,
                root: top.id,
            };
            tx.tree().trash_subtree(top.tenant, top.id, &trash).await?;
            let mut touched = top.clone();
            touched.touch(self.now);
            tx.tree().update(&touched).await?;
        }
        tx.tree().mark_purging(top.tenant, top.id).await
    }
}

/// `node` is in the trash because it was trashed itself (not with a folder).
pub(crate) fn is_own_trash_root(node: &Node) -> bool {
    node.trash.as_ref().is_some_and(|t| t.root == node.id)
}

/// Deletes the next part of at most `limit` nodes of `top`'s subtree in `tx`
/// (`TreeRepo::next_delete_part`), releases the deleted versions (blob references and bytes,
/// through `meter`) and deletes the deleted nodes' `parent` relationships through the outbox.
pub(crate) async fn remove_part(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    top: NodeId,
    limit: u16,
) -> Result<Part, AppError> {
    let doomed = tx.tree().next_delete_part(tenant, top, limit).await?;
    let ids: Vec<NodeId> = doomed.iter().map(|n| n.id).collect();
    let deleted = tx.tree().delete_nodes(tenant, &ids).await?;
    let versions: Vec<DeletedVersion> = deleted.iter().flat_map(|d| d.versions.clone()).collect();
    release_versions(tx, meter, tenant, &versions).await?;
    let parents = doomed
        .iter()
        .map(parent_of)
        .collect::<Result<Vec<_>, _>>()?;
    enqueue(
        tx,
        parents.into_iter().map(RelationshipOp::Delete).collect(),
    )
    .await?;
    Ok(Part {
        removed: deleted.len(),
        done: ids.contains(&top),
    })
}
