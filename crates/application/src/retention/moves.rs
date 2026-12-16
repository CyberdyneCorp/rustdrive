//! Holds follow the content that leaves a held folder (R7). Every place where a node, with its
//! subtree, changes parent goes through [`move_subtree`] or [`restore_subtree`]:
//! `scripts/check_deletion_paths.py` fails on a direct call of the repository's.

use rustdrive_domain::{EventKind, NewEvent, Node, NodeId, NodeName, SubjectId, Timestamp};
use serde_json::json;

use super::gate::DeletionLock;
use crate::error::AppError;
use crate::ports::Departure;
use crate::uow::Tx;

/// Who moves a node, and when; `by` is `None` for a system action.
#[derive(Debug, Clone, Copy)]
pub struct Mover<'a> {
    pub by: Option<&'a SubjectId>,
    pub at: Timestamp,
}

/// Moves `node` with its subtree under `to` (`TreeRepo::move_subtree`), after giving it to the
/// holds it would leave. The lock keeps a hold from being placed in between.
pub async fn move_subtree(
    tx: &mut dyn Tx,
    _lock: &DeletionLock,
    node: &Node,
    to: NodeId,
    mover: Mover<'_>,
) -> Result<(), AppError> {
    follow(tx, node, to, mover).await?;
    tx.tree().move_subtree(node, to).await
}

/// Takes `node` out of the trash to `to` as `name` (`TreeRepo::restore_subtree`), after giving
/// it to the holds it would leave (none when `to` is where it was).
pub async fn restore_subtree(
    tx: &mut dyn Tx,
    _lock: &DeletionLock,
    node: &Node,
    (to, name): (NodeId, &NodeName),
    mover: Mover<'_>,
) -> Result<(), AppError> {
    follow(tx, node, to, mover).await?;
    let (tenant, id) = (node.tenant, node.id);
    tx.tree().restore_subtree(tenant, id, to, name).await
}

/// Each hold that gains the node changed: a `legal_hold.changed` (audited, hidden) says so, or a
/// recheck against an audit export could not tell what the hold is on (R18).
async fn follow(
    tx: &mut dyn Tx,
    node: &Node,
    to: NodeId,
    mover: Mover<'_>,
) -> Result<(), AppError> {
    let departure = Departure {
        tenant: node.tenant,
        node: node.id,
        new_parent: to,
        by: mover.by,
        at: mover.at,
    };
    for hold in tx.legal_holds().follow_move(departure).await? {
        let kind = if node.is_folder() { "folder" } else { "file" };
        let event = NewEvent::new(node.tenant, EventKind::LegalHoldChanged, mover.by.cloned())
            .field("hold", hold.to_string())
            .field(
                "added",
                json!([{ "kind": kind, "id": node.id.to_string() }]),
            )
            .field("derived", true);
        tx.events().append(&event).await?;
    }
    Ok(())
}
