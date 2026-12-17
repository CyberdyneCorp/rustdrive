//! The compensations of the phase-1 operations that change the graph (design D-2.4, B3).
//!
//! Each runs after the operation committed, so another request may have changed the same rows
//! in between (a promotion of the member just added, a second move of the node just moved).
//! Each therefore locks the rows first and undoes the operation only while they still hold
//! what it wrote; otherwise it leaves them and answers [`GraphUndo::Keep`], so the relay
//! delivers the operation's entries and then the later ones, in commit order.
//!
//! Each records what it undid as an event with `"reason": "compensated"`, so the change feed
//! that showed the original change shows its undoing too.

use std::collections::BTreeSet;

use async_trait::async_trait;
use rustdrive_domain::{
    Deletion, DriveId, DriveMember, EventKind, NewEvent, Node, NodeId, SubjectId, TenantId,
    Timestamp, Trash, Upload,
};

use super::delivery::{Compensation, GraphUndo};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::DeletionScope;
use crate::quota::{self, Meter};
use crate::retention::{Mover, Refusal, RefusedOperation, lock_deletions, move_subtree};
use crate::uow::Tx;
use crate::usecases::tree::{delete_subtree_rows, subtree_nodes};
use crate::usecases::upload::reserves;

const REASON: &str = "compensated";

/// Whether `current` is still the node as the operation left it (`written`): same revision,
/// same place, not trashed. Every change of a node's own state bumps its revision.
fn untouched(current: Option<&Node>, written: &Node) -> bool {
    current.is_some_and(|c| {
        c.revision == written.revision && c.parent == written.parent && c.trash == written.trash
    })
}

/// Deletes what the operation created (a folder, a shortcut, an uploaded file, a copied
/// subtree, the folders of a path), with their versions, releasing their blob references. A
/// resumable upload's row goes back to its committing state, so the client's retry commits
/// again.
///
/// Undone only while every created node is untouched and nothing else is in their subtree (no
/// child created, moved in or out since), and while no legal hold or minimum retention keeps
/// them (retention P13): otherwise they stay, and the relay delivers their relationships.
#[derive(Debug, Clone)]
pub struct RemoveCreated {
    pub tenant: TenantId,
    /// The created nodes as committed, the topmost first; the others are in its subtree.
    pub created: Vec<Node>,
    pub actor: SubjectId,
    pub upload: Option<Upload>,
}

impl RemoveCreated {
    pub fn new(ctx: &RequestContext, created: Vec<Node>, upload: Option<Upload>) -> Self {
        Self {
            tenant: ctx.tenant,
            created,
            actor: ctx.subject.clone(),
            upload,
        }
    }

    /// Locks the created nodes and checks that they, and only they, are as committed.
    async fn untouched(&self, tx: &mut dyn Tx, top: &Node) -> Result<bool, AppError> {
        for node in &self.created {
            let current = tx.tree().get_for_update(self.tenant, node.id).await?;
            if !untouched(current.as_ref(), node) {
                return Ok(false);
            }
        }
        let below: BTreeSet<NodeId> = subtree_nodes(tx, self.tenant, top.id)
            .await?
            .iter()
            .map(|n| n.id)
            .collect();
        let created: BTreeSet<NodeId> = self.created[1..].iter().map(|n| n.id).collect();
        Ok(below == created)
    }
}

#[async_trait]
impl Compensation for RemoveCreated {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        let Some(top) = self.created.first() else {
            return Ok(GraphUndo::Revert);
        };
        let lock = lock_deletions(tx, self.tenant).await?;
        if !self.untouched(tx, top).await? {
            return Ok(GraphUndo::Keep);
        }
        let subtree = DeletionScope::Subtree(top.id);
        if lock.is_preserved(tx, subtree, Deletion::Automatic).await? {
            Refusal::new(
                self.tenant,
                Some(&self.actor),
                RefusedOperation::UndoCreation,
            )
            .on(|e| e.node(top))
            .append(tx)
            .await?;
            return Ok(GraphUndo::Keep);
        }
        // Exactly the created nodes: reverting the operation's batches unlinks them all. A
        // compensation adjusts the counters only; the next change of the tenant moves levels.
        let meter = Meter::counters_only(top.updated_at);
        let removed = delete_subtree_rows(tx, &lock, meter, self.tenant, top.id)
            .await?
            .len();
        let event = NewEvent::new(
            self.tenant,
            EventKind::FileDeleted,
            Some(self.actor.clone()),
        )
        .node(top)
        .field("name", top.name.as_str())
        .field("nodes", removed)
        .field("reason", REASON);
        tx.events().append(&event).await?;
        if let Some(upload) = &self.upload {
            tx.uploads().update(upload).await?;
            // Committing again, the session holds its reservation again (Q10).
            if reserves(upload.state) {
                let (tenant, by) = (upload.tenant, &upload.created_by);
                quota::rereserve(tx, meter, tenant, by, upload.length).await?;
            }
        }
        Ok(GraphUndo::Revert)
    }
}

/// Moves a node back where it was, with the name and fields it had (`before`), unless it
/// changed again after the move (`after`, as the move committed it). Holds the node gained by
/// leaving a held folder stay on it, and those on the folder it entered follow it back.
#[derive(Debug, Clone)]
pub struct MoveBack {
    pub before: Node,
    pub after: Node,
    pub actor: SubjectId,
    pub at: Timestamp,
}

#[async_trait]
impl Compensation for MoveBack {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        let before = &self.before;
        let Some(parent) = before.parent else {
            return Err(AppError::internal("a moved node has no parent"));
        };
        let lock = lock_deletions(tx, before.tenant).await?;
        let current = tx.tree().get_for_update(before.tenant, before.id).await?;
        if !untouched(current.as_ref(), &self.after) {
            return Ok(GraphUndo::Keep);
        }
        let mut restored = Node {
            revision: self.after.revision,
            ..before.clone()
        };
        restored.touch(self.at);
        let mover = Mover {
            by: Some(&self.actor),
            at: self.at,
        };
        move_subtree(tx, &lock, &restored, parent, mover).await?;
        tx.tree().update(&restored).await?;
        let from = self.after.parent.map(|p| p.to_string());
        let event = NewEvent::new(
            before.tenant,
            EventKind::FileMoved,
            Some(self.actor.clone()),
        )
        .node(&restored)
        .change("parent", from, parent.to_string())
        .field("reason", REASON);
        tx.events().append(&event).await?;
        Ok(GraphUndo::Revert)
    }
}

/// Puts a restored node back in the trash where the restore left it, unless it changed again
/// since (`restored` is its revision after the restore). Its new parent stays either way, so
/// the graph keeps the restore's `parent` rewrite and the relay delivers it.
#[derive(Debug, Clone)]
pub struct Retrash {
    pub tenant: TenantId,
    pub node: NodeId,
    pub restored: u64,
    pub trash: Trash,
    pub at: Timestamp,
}

#[async_trait]
impl Compensation for Retrash {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        let current = tx.tree().get_for_update(self.tenant, self.node).await?;
        let Some(mut node) = current.filter(|n| n.revision == self.restored && !n.is_trashed())
        else {
            return Ok(GraphUndo::Keep);
        };
        tx.tree()
            .trash_subtree(self.tenant, self.node, &self.trash)
            .await?;
        node.touch(self.at);
        tx.tree().update(&node).await?;
        let event = NewEvent::new(
            self.tenant,
            EventKind::FileTrashed,
            Some(self.trash.by.clone()),
        )
        .node(&node)
        .field("reason", REASON);
        tx.events().append(&event).await?;
        Ok(GraphUndo::Keep)
    }
}

/// Gives a drive member back their previous role (`None`: not a member), unless their
/// membership changed again after the operation (`after`, as it committed it).
#[derive(Debug, Clone)]
pub struct RestoreMember {
    pub tenant: TenantId,
    pub drive: DriveId,
    pub subject: SubjectId,
    pub previous: Option<DriveMember>,
    pub after: Option<DriveMember>,
    pub actor: SubjectId,
}

/// Whether two membership rows are the same version: role, who set it and when (to the
/// microsecond the database keeps).
fn same_member(a: Option<&DriveMember>, b: Option<&DriveMember>) -> bool {
    let version = |m: &DriveMember| {
        let micros = m.added_at.unix_timestamp_nanos() / 1000;
        (m.role, m.added_by.clone(), micros)
    };
    a.map(version) == b.map(version)
}

#[async_trait]
impl Compensation for RestoreMember {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        // The lock every membership change takes (see `usecases::drives`).
        if tx
            .drives()
            .get_for_update(self.tenant, self.drive)
            .await?
            .is_none()
        {
            return Ok(GraphUndo::Keep);
        }
        let current = tx
            .drives()
            .member(self.tenant, self.drive, &self.subject)
            .await?;
        if !same_member(current.as_ref(), self.after.as_ref()) {
            return Ok(GraphUndo::Keep);
        }
        let event = if let Some(previous) = &self.previous {
            tx.drives().put_member(previous).await?;
            self.event(EventKind::DriveMemberAdded)
                .field("role", previous.role.as_str())
        } else {
            tx.drives()
                .remove_member(self.tenant, self.drive, &self.subject)
                .await?;
            self.event(EventKind::DriveMemberRemoved)
        };
        tx.events().append(&event).await?;
        Ok(GraphUndo::Revert)
    }
}

impl RestoreMember {
    fn event(&self, kind: EventKind) -> NewEvent {
        NewEvent::new(self.tenant, kind, Some(self.actor.clone()))
            .drive(self.drive)
            .field("subject", self.subject.as_str())
            .field("reason", REASON)
    }
}

/// A new drive stays: its organizer is retried by the relay, and the drive becomes usable
/// once the graph has it. A personal drive is found again by the next request; a shared one
/// shows in its creator's list then.
#[derive(Debug, Clone, Copy)]
pub struct KeepDrive;

#[async_trait]
impl Compensation for KeepDrive {
    async fn undo(&self, _: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        Ok(GraphUndo::Keep)
    }
}
