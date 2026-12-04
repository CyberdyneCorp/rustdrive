//! The compensations of the phase-1 operations that change the graph (design D-2.4, B3).
//!
//! Each records what it undid as an event with `"reason": "compensated"`, so the change feed
//! that showed the original change shows its undoing too.

use async_trait::async_trait;
use rustdrive_domain::{
    DriveId, DriveMember, EventKind, NewEvent, Node, NodeId, SubjectId, TenantId, Timestamp, Trash,
    Upload,
};

use super::delivery::{Compensation, GraphUndo};
use crate::error::AppError;
use crate::uow::Tx;
use crate::usecases::tree::remove_subtree;

const REASON: &str = "compensated";

/// Deletes a node the operation created (a folder, a shortcut, an uploaded file, a copied
/// subtree), with its versions, releasing their blob references. A resumable upload's row goes
/// back to its committing state, so the client's retry commits again.
#[derive(Debug, Clone)]
pub struct RemoveCreated {
    pub tenant: TenantId,
    pub node: NodeId,
    pub actor: SubjectId,
    pub upload: Option<Upload>,
}

#[async_trait]
impl Compensation for RemoveCreated {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<(), AppError> {
        if let Some(node) = tx.tree().get_for_update(self.tenant, self.node).await? {
            let removed = remove_subtree(tx, self.tenant, node.id).await?;
            let event = NewEvent::new(
                self.tenant,
                EventKind::FileDeleted,
                Some(self.actor.clone()),
            )
            .node(&node)
            .field("name", node.name.as_str())
            .field("nodes", removed)
            .field("reason", REASON);
            tx.events().append(&event).await?;
        }
        if let Some(upload) = &self.upload {
            tx.uploads().update(upload).await?;
        }
        Ok(())
    }
}

/// Moves a node back where it was, with the name and fields it had (`before`).
#[derive(Debug, Clone)]
pub struct MoveBack {
    pub before: Node,
    pub actor: SubjectId,
    pub at: Timestamp,
}

#[async_trait]
impl Compensation for MoveBack {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<(), AppError> {
        let before = &self.before;
        let Some(parent) = before.parent else {
            return Err(AppError::internal("a moved node has no parent"));
        };
        let current = tx
            .tree()
            .get_for_update(before.tenant, before.id)
            .await?
            .ok_or_else(AppError::not_found)?;
        let mut restored = Node {
            revision: current.revision,
            ..before.clone()
        };
        restored.touch(self.at);
        tx.tree().move_subtree(&restored, parent).await?;
        tx.tree().update(&restored).await?;
        let from = current.parent.map(|p| p.to_string());
        let event = NewEvent::new(
            before.tenant,
            EventKind::FileMoved,
            Some(self.actor.clone()),
        )
        .node(&restored)
        .change("parent", from, parent.to_string())
        .field("reason", REASON);
        tx.events().append(&event).await?;
        Ok(())
    }
}

/// Puts a restored node back in the trash where the restore left it. Its new parent stays, so
/// the graph keeps the restore's `parent` rewrite and the relay delivers it.
#[derive(Debug, Clone)]
pub struct Retrash {
    pub tenant: TenantId,
    pub node: NodeId,
    pub trash: Trash,
    pub at: Timestamp,
}

#[async_trait]
impl Compensation for Retrash {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<(), AppError> {
        let mut node = tx
            .tree()
            .get_for_update(self.tenant, self.node)
            .await?
            .ok_or_else(AppError::not_found)?;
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
        Ok(())
    }

    fn graph(&self) -> GraphUndo {
        GraphUndo::Keep
    }
}

/// Gives a drive member back their previous role (`None`: not a member).
#[derive(Debug, Clone)]
pub struct RestoreMember {
    pub tenant: TenantId,
    pub drive: DriveId,
    pub subject: SubjectId,
    pub previous: Option<DriveMember>,
    pub actor: SubjectId,
}

#[async_trait]
impl Compensation for RestoreMember {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<(), AppError> {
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
        Ok(())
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
    async fn undo(&self, _: &mut dyn Tx) -> Result<(), AppError> {
        Ok(())
    }

    fn graph(&self) -> GraphUndo {
        GraphUndo::Keep
    }
}
