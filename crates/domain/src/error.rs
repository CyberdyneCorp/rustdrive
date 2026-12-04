//! Violations of domain invariants. The application layer maps each to a stable API code.

use crate::ids::NodeId;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DomainError {
    /// A node name breaks the naming rules (see [`crate::NodeName`]).
    #[error("invalid name: {0}")]
    InvalidName(&'static str),
    /// A non-trashed sibling already has this name.
    #[error("a sibling already has this name")]
    NameConflict,
    /// A folder would become its own ancestor.
    #[error("a folder cannot be moved into itself or one of its descendants")]
    Cycle,
    /// The node would sit deeper than the nesting limit allows.
    #[error("the folder nesting limit of {max} levels would be exceeded")]
    DepthLimit { max: u16 },
    /// Only folders can hold children.
    #[error("node {0} is not a folder")]
    NotAFolder(NodeId),
    /// Phase 1 keeps every move and copy inside one drive.
    #[error("nodes cannot move or be copied across drives")]
    CrossDrive,
    /// The operation needs a node that is not in the trash (or the reverse).
    #[error("the node's trash state does not allow this operation")]
    TrashState,
    /// A drive root cannot be renamed, moved, trashed or deleted.
    #[error("a drive root cannot be changed this way")]
    DriveRoot,
}
