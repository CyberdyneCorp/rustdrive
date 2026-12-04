//! Tree invariants: unique sibling names, no cycles, and the nesting depth limit.
//!
//! Every interface (REST, S3, WebDAV, MCP, CLI, sync) reaches these through the shared tree use
//! cases, so the rules hold everywhere.

use crate::error::DomainError;
use crate::ids::NodeId;
use crate::name::NodeName;
use crate::node::Node;

/// How many levels below its drive root a node may sit (default 14, decision in design.md:
/// Pyloros checks stop at 16 hops and group or org access needs two of them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepthLimit(u16);

impl DepthLimit {
    pub const DEFAULT: DepthLimit = DepthLimit(14);

    pub const fn new(max: u16) -> Self {
        Self(max)
    }

    pub const fn max(self) -> u16 {
        self.0
    }

    /// Depth of a node placed under a parent at `parent_depth`, when the node's own subtree is
    /// `subtree_height` levels tall (0 for a leaf). Fails if the deepest node would exceed the
    /// limit.
    pub fn place(self, parent_depth: u16, subtree_height: u16) -> Result<u16, DomainError> {
        let depth = u32::from(parent_depth) + 1;
        if depth + u32::from(subtree_height) > u32::from(self.0) {
            return Err(DomainError::DepthLimit { max: self.0 });
        }
        // `depth <= self.0`, so it fits.
        Ok(u16::try_from(depth).unwrap_or(u16::MAX))
    }
}

impl Default for DepthLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Fails when `name` equals the name of a non-trashed sibling other than `except` (the node
/// being renamed or moved).
pub fn ensure_unique_name<'a>(
    name: &NodeName,
    siblings: impl IntoIterator<Item = &'a Node>,
    except: Option<NodeId>,
) -> Result<(), DomainError> {
    let clash = siblings
        .into_iter()
        .any(|s| Some(s.id) != except && !s.is_trashed() && &s.name == name);
    if clash {
        Err(DomainError::NameConflict)
    } else {
        Ok(())
    }
}

/// Fails when moving `moving` under `target` would make it its own ancestor. `target_ancestors`
/// lists the target's ancestors (any order, the target itself excluded).
pub fn ensure_no_cycle(
    moving: NodeId,
    target: NodeId,
    target_ancestors: &[NodeId],
) -> Result<(), DomainError> {
    if moving == target || target_ancestors.contains(&moving) {
        Err(DomainError::Cycle)
    } else {
        Ok(())
    }
}

/// Everything a move or copy must satisfy before it touches storage. Returns the node's new
/// depth.
#[derive(Debug, Clone, Copy)]
pub struct Placement<'a> {
    /// The node being moved or copied.
    pub node: &'a Node,
    /// The folder it goes into.
    pub target: &'a Node,
    /// The target's ancestors, root first or in any order.
    pub target_ancestors: &'a [NodeId],
    /// Height of the node's subtree (0 for a file or empty folder).
    pub subtree_height: u16,
}

impl Placement<'_> {
    /// Checks a move: not a root, same drive, live folder target, no cycle, depth limit.
    pub fn check_move(&self, limit: DepthLimit) -> Result<u16, DomainError> {
        if self.node.is_root() {
            return Err(DomainError::DriveRoot);
        }
        ensure_no_cycle(self.node.id, self.target.id, self.target_ancestors)?;
        self.check_copy(limit)
    }

    /// Checks a copy: same drive, live folder target, depth limit.
    pub fn check_copy(&self, limit: DepthLimit) -> Result<u16, DomainError> {
        if self.node.drive != self.target.drive {
            return Err(DomainError::CrossDrive);
        }
        self.target.ensure_live_folder()?;
        limit.place(self.target.depth, self.subtree_height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{DriveId, SubjectId};
    use crate::node::tests::{at, new, root};
    use crate::node::{NodeKind, Trash};
    use uuid::Uuid;

    fn folder(parent: &Node, id: u128, name: &str) -> Node {
        Node::child_of(parent, new(id, NodeKind::Folder, name), DepthLimit::DEFAULT).unwrap()
    }

    /// root → n1 → n2 → ... → n`levels`, returned root first.
    fn chain(levels: u16) -> Vec<Node> {
        let mut nodes = vec![root()];
        for i in 0..levels {
            let parent = nodes.last().unwrap();
            let next = Node::child_of(
                parent,
                new(100 + u128::from(i), NodeKind::Folder, &format!("l{i}")),
                DepthLimit::new(u16::MAX),
            )
            .unwrap();
            nodes.push(next);
        }
        nodes
    }

    #[test]
    fn sibling_names_must_be_unique() {
        let r = root();
        let a = folder(&r, 10, "Reports");
        let b = folder(&r, 11, "Other");
        let name = NodeName::parse("Reports").unwrap();
        assert_eq!(
            ensure_unique_name(&name, [&a, &b], None),
            Err(DomainError::NameConflict)
        );
        let fresh = NodeName::parse("New").unwrap();
        assert!(ensure_unique_name(&fresh, [&a, &b], None).is_ok());
    }

    #[test]
    fn a_node_does_not_clash_with_itself_or_trashed_siblings() {
        let r = root();
        let a = folder(&r, 10, "Reports");
        let name = NodeName::parse("Reports").unwrap();
        assert!(ensure_unique_name(&name, [&a], Some(a.id)).is_ok());
        let mut trashed = a.clone();
        trashed.trash = Some(Trash {
            at: at(),
            by: SubjectId::new("alice"),
            root: a.id,
        });
        assert!(ensure_unique_name(&name, [&trashed], None).is_ok());
    }

    #[test]
    fn names_compare_case_sensitively() {
        let r = root();
        let a = folder(&r, 10, "Reports");
        let lower = NodeName::parse("reports").unwrap();
        assert!(ensure_unique_name(&lower, [&a], None).is_ok());
    }

    #[test]
    fn moving_into_itself_or_a_descendant_is_a_cycle() {
        let nodes = chain(3);
        let (a, child, grandchild) = (&nodes[1], &nodes[2], &nodes[3]);
        let ancestors_of = |n: &Node| -> Vec<NodeId> {
            nodes
                .iter()
                .take(usize::from(n.depth))
                .map(|x| x.id)
                .collect()
        };
        assert_eq!(
            ensure_no_cycle(a.id, a.id, &ancestors_of(a)),
            Err(DomainError::Cycle)
        );
        assert_eq!(
            ensure_no_cycle(a.id, child.id, &ancestors_of(child)),
            Err(DomainError::Cycle)
        );
        assert_eq!(
            ensure_no_cycle(a.id, grandchild.id, &ancestors_of(grandchild)),
            Err(DomainError::Cycle)
        );
        assert!(ensure_no_cycle(grandchild.id, a.id, &ancestors_of(a)).is_ok());
    }

    #[test]
    fn depth_limit_allows_level_14_and_refuses_15() {
        let limit = DepthLimit::DEFAULT;
        assert_eq!(limit.place(13, 0), Ok(14));
        assert_eq!(limit.place(14, 0), Err(DomainError::DepthLimit { max: 14 }));
    }

    #[test]
    fn create_inside_a_folder_14_levels_deep_is_refused() {
        let nodes = chain(14);
        let deepest = nodes.last().unwrap();
        assert_eq!(deepest.depth, 14);
        let err = Node::child_of(
            deepest,
            new(999, NodeKind::Folder, "x"),
            DepthLimit::DEFAULT,
        );
        assert_eq!(err, Err(DomainError::DepthLimit { max: 14 }));
    }

    #[test]
    fn moving_a_tall_subtree_counts_its_height() {
        // A folder whose subtree is 5 levels deep, moved into a folder 10 levels below the root.
        let nodes = chain(10);
        let target = &nodes[10];
        let ancestors: Vec<NodeId> = nodes[..10].iter().map(|n| n.id).collect();
        let r = &nodes[0];
        let moving = folder(r, 500, "tall");
        let placement = Placement {
            node: &moving,
            target,
            target_ancestors: &ancestors,
            subtree_height: 5,
        };
        assert_eq!(
            placement.check_move(DepthLimit::DEFAULT),
            Err(DomainError::DepthLimit { max: 14 })
        );
        let short = Placement {
            subtree_height: 3,
            ..placement
        };
        assert_eq!(short.check_move(DepthLimit::DEFAULT), Ok(11));
    }

    #[test]
    fn moves_stay_in_one_drive_and_never_move_a_root() {
        let r = root();
        let a = folder(&r, 10, "a");
        let mut other_drive = folder(&r, 11, "b");
        other_drive.drive = DriveId::from_uuid(Uuid::from_u128(77));
        let cross = Placement {
            node: &a,
            target: &other_drive,
            target_ancestors: &[],
            subtree_height: 0,
        };
        assert_eq!(
            cross.check_move(DepthLimit::DEFAULT),
            Err(DomainError::CrossDrive)
        );
        let root_move = Placement {
            node: &r,
            target: &a,
            target_ancestors: &[r.id],
            subtree_height: 1,
        };
        assert_eq!(
            root_move.check_move(DepthLimit::DEFAULT),
            Err(DomainError::DriveRoot)
        );
    }

    #[test]
    fn copies_into_a_file_are_refused() {
        let r = root();
        let file = Node::child_of(&r, new(10, NodeKind::File, "f"), DepthLimit::DEFAULT).unwrap();
        let a = folder(&r, 11, "a");
        let p = Placement {
            node: &a,
            target: &file,
            target_ancestors: &[r.id],
            subtree_height: 0,
        };
        assert_eq!(
            p.check_copy(DepthLimit::DEFAULT),
            Err(DomainError::NotAFolder(file.id))
        );
    }
}
