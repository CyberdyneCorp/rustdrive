//! The label catalog and labels on nodes (W2-LABELS, tasks 3.1 to 3.3). Admins and members
//! create labels; only admins rename, recolor and delete them (decision C13).
//!
//! Catalog changes are `label.created|updated|deleted` events, hidden from the change feed and
//! audited. A label attached to or detached from a node is a `metadata.updated` event of the
//! virtual namespace `system.labels` on that node, written in the same transaction (decision
//! C6); deleting a label writes one per node it leaves. Events name labels and nodes only.

mod catalog;
mod on_nodes;

#[cfg(test)]
mod tests;

pub use catalog::{LabelChanges, NewLabel, create_label, delete_label, list_labels, update_label};
pub use on_nodes::{attach_label, detach_label};

use rustdrive_domain::{DriveId, EventKind, LabelId, Namespace, NewEvent, NodeId};

use crate::context::RequestContext;

/// How a node's labels changed, as the `change` of its `metadata.updated` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Attached,
    Detached,
}

impl Change {
    fn as_str(self) -> &'static str {
        match self {
            Change::Attached => "attached",
            Change::Detached => "detached",
        }
    }
}

/// `metadata.updated` of `system.labels` on `node` of `drive`: `label` was attached or
/// detached.
fn labels_changed(
    ctx: &RequestContext,
    (drive, node): (DriveId, NodeId),
    label: LabelId,
    change: Change,
) -> NewEvent {
    NewEvent::new(
        ctx.tenant,
        EventKind::MetadataUpdated,
        Some(ctx.subject.clone()),
    )
    .drive(drive)
    .node_id(node)
    .field("namespace", Namespace::SYSTEM_LABELS)
    .field("label", label.to_string())
    .field("change", change.as_str())
}
