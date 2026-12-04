//! Nodes: files, folders and shortcuts in a drive's tree.

use crate::Timestamp;
use crate::error::DomainError;
use crate::ids::{DriveId, NodeId, SubjectId, TenantId, VersionId};
use crate::name::NodeName;
use crate::tree::DepthLimit;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeKind {
    Folder,
    File,
    /// Points at another node of the same tenant. Grants no access to it.
    Shortcut {
        target: NodeId,
    },
}

impl NodeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeKind::Folder => "folder",
            NodeKind::File => "file",
            NodeKind::Shortcut { .. } => "shortcut",
        }
    }
}

/// Why and since when a node is in the trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trash {
    pub at: Timestamp,
    pub by: SubjectId,
    /// The node the user trashed. Its descendants carry the same root, so a restore brings
    /// back exactly what was trashed together.
    pub root: NodeId,
}

/// A file, folder or shortcut. A drive root is a folder with no parent at depth 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub id: NodeId,
    pub tenant: TenantId,
    pub drive: DriveId,
    pub parent: Option<NodeId>,
    pub kind: NodeKind,
    pub name: NodeName,
    /// Edges from the drive root: the root is 0, its children 1.
    pub depth: u16,
    pub mime_type: Option<String>,
    /// Size of the current version in bytes (0 for folders and shortcuts).
    pub size: u64,
    pub current_version: Option<VersionId>,
    pub description: Option<String>,
    /// Folders only: new uploads below it use random DEKs and no dedup.
    pub confidential: bool,
    /// Increases on every change of the node's own state; the `ETag` derives from it.
    pub revision: u64,
    pub trash: Option<Trash>,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// What every new node needs besides its place in the tree.
#[derive(Debug, Clone)]
pub struct NewNode {
    pub id: NodeId,
    pub kind: NodeKind,
    pub name: NodeName,
    pub created_by: SubjectId,
    pub at: Timestamp,
}

impl Node {
    /// The root folder of a new drive.
    pub fn root(tenant: TenantId, drive: DriveId, new: NewNode) -> Node {
        Node::build(
            tenant,
            drive,
            None,
            0,
            NewNode {
                kind: NodeKind::Folder,
                ..new
            },
        )
    }

    /// A new child of `parent`. Enforces that the parent is a live folder and the nesting limit.
    /// Name uniqueness needs the siblings, see [`crate::tree::ensure_unique_name`].
    pub fn child_of(parent: &Node, new: NewNode, limit: DepthLimit) -> Result<Node, DomainError> {
        parent.ensure_live_folder()?;
        let depth = limit.place(parent.depth, 0)?;
        Ok(Node::build(
            parent.tenant,
            parent.drive,
            Some(parent.id),
            depth,
            new,
        ))
    }

    fn build(
        tenant: TenantId,
        drive: DriveId,
        parent: Option<NodeId>,
        depth: u16,
        new: NewNode,
    ) -> Node {
        Node {
            id: new.id,
            tenant,
            drive,
            parent,
            kind: new.kind,
            name: new.name,
            depth,
            mime_type: None,
            size: 0,
            current_version: None,
            description: None,
            confidential: false,
            revision: 1,
            trash: None,
            created_by: new.created_by,
            created_at: new.at,
            updated_at: new.at,
        }
    }

    pub fn is_root(&self) -> bool {
        self.parent.is_none()
    }

    pub fn is_folder(&self) -> bool {
        self.kind == NodeKind::Folder
    }

    pub fn is_trashed(&self) -> bool {
        self.trash.is_some()
    }

    /// Fails unless this is a folder that is not in the trash.
    pub fn ensure_live_folder(&self) -> Result<(), DomainError> {
        if !self.is_folder() {
            return Err(DomainError::NotAFolder(self.id));
        }
        if self.is_trashed() {
            return Err(DomainError::TrashState);
        }
        Ok(())
    }

    /// Records a change of the node's own state: new revision (hence new `ETag`) and time.
    pub fn touch(&mut self, at: Timestamp) {
        self.revision += 1;
        self.updated_at = at;
    }

    /// Renames the node. Sibling uniqueness is checked separately.
    pub fn rename(&mut self, name: NodeName, at: Timestamp) -> Result<(), DomainError> {
        if self.is_root() {
            return Err(DomainError::DriveRoot);
        }
        self.name = name;
        self.touch(at);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use uuid::Uuid;

    pub(crate) fn at() -> Timestamp {
        time::macros::datetime!(2026-12-04 12:00 UTC)
    }

    pub(crate) fn new(id: u128, kind: NodeKind, name: &str) -> NewNode {
        NewNode {
            id: NodeId::from_uuid(Uuid::from_u128(id)),
            kind,
            name: NodeName::parse(name).unwrap(),
            created_by: SubjectId::new("alice"),
            at: at(),
        }
    }

    pub(crate) fn root() -> Node {
        Node::root(
            TenantId::from_uuid(Uuid::from_u128(1)),
            DriveId::from_uuid(Uuid::from_u128(2)),
            new(3, NodeKind::File, "My Drive"),
        )
    }

    #[test]
    fn root_is_a_folder_at_depth_zero() {
        let r = root();
        assert!(r.is_root() && r.is_folder());
        assert_eq!(r.depth, 0);
        assert_eq!(r.revision, 1);
    }

    #[test]
    fn child_inherits_tenant_and_drive_one_level_down() {
        let r = root();
        let c =
            Node::child_of(&r, new(4, NodeKind::Folder, "Reports"), DepthLimit::DEFAULT).unwrap();
        assert_eq!(
            (c.tenant, c.drive, c.parent),
            (r.tenant, r.drive, Some(r.id))
        );
        assert_eq!(c.depth, 1);
    }

    #[test]
    fn only_live_folders_hold_children() {
        let r = root();
        let file =
            Node::child_of(&r, new(4, NodeKind::File, "a.txt"), DepthLimit::DEFAULT).unwrap();
        let err = Node::child_of(&file, new(5, NodeKind::File, "b"), DepthLimit::DEFAULT);
        assert_eq!(err, Err(DomainError::NotAFolder(file.id)));

        let mut trashed = r.clone();
        trashed.trash = Some(Trash {
            at: at(),
            by: SubjectId::new("alice"),
            root: r.id,
        });
        let err = Node::child_of(&trashed, new(5, NodeKind::Folder, "x"), DepthLimit::DEFAULT);
        assert_eq!(err, Err(DomainError::TrashState));
    }

    #[test]
    fn rename_bumps_revision_but_not_for_roots() {
        let r = root();
        let mut c = Node::child_of(&r, new(4, NodeKind::Folder, "a"), DepthLimit::DEFAULT).unwrap();
        c.rename(NodeName::parse("b").unwrap(), at()).unwrap();
        assert_eq!((c.name.as_str(), c.revision), ("b", 2));
        let mut r = r;
        assert_eq!(
            r.rename(NodeName::parse("x").unwrap(), at()),
            Err(DomainError::DriveRoot)
        );
    }
}
