//! Legal holds (change `retention-legal-hold-worm`, decisions R7 to R9): content a tenant must
//! keep, whoever asks for its deletion.
//!
//! A hold names files, folders, drives and users. A folder or drive covers everything below it,
//! a user their personal drive and every version they created. Coverage is computed from a
//! node's place and a version's creator, never copied to them, so new content is covered at
//! once. A node moved out of a held folder becomes a derived target of the hold.

use std::time::Duration;

use crate::Timestamp;
use crate::error::DomainError;
use crate::ids::{HoldId, NodeId, SubjectId, TenantId};
use crate::ipfs::wire_enum;
use crate::node::{Node, NodeKind};

/// Targets a person may put on one hold; derived targets do not count.
pub const MAX_HOLD_TARGETS: usize = 1000;

/// How long a lifted hold still protects its content from automatic deletion (R8). The database
/// holds the same value (`rustdrive_release_grace`, migration 1401).
pub const RELEASE_GRACE: Duration = Duration::from_hours(7 * 24);

/// Who deletes: what a hold lifted less than [`RELEASE_GRACE`] ago still stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Deletion {
    /// Somebody asked for it: only active holds count.
    Requested,
    /// The trash purge or version pruning: a lifted hold counts for the grace period.
    Automatic,
}

wire_enum! {
    /// What a hold target is (`legal_hold_targets.kind`).
    HoldTargetKind {
        File => "file",
        Folder => "folder",
        /// Stored as the drive's root folder.
        Drive => "drive",
        User => "user",
    }
}

/// What a hold is on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HoldTarget {
    /// A file; as a derived target, also a shortcut that was in a held folder.
    File(NodeId),
    /// A folder with everything below it.
    Folder(NodeId),
    /// A drive, by its root folder.
    Drive(NodeId),
    /// The user's personal drive and every version they created, in any drive.
    User(SubjectId),
}

impl HoldTarget {
    /// The target for `node`: a drive root stands for its drive. A shortcut holds no content, so
    /// it is refused.
    pub fn of_node(node: &Node) -> Result<Self, DomainError> {
        match node.kind {
            NodeKind::File => Ok(HoldTarget::File(node.id)),
            NodeKind::Folder if node.is_root() => Ok(HoldTarget::Drive(node.id)),
            NodeKind::Folder => Ok(HoldTarget::Folder(node.id)),
            NodeKind::Shortcut { .. } => Err(DomainError::InvalidLegalHold(
                "a shortcut cannot be held; hold the file or folder it points at",
            )),
        }
    }

    pub fn kind(&self) -> HoldTargetKind {
        match self {
            HoldTarget::File(_) => HoldTargetKind::File,
            HoldTarget::Folder(_) => HoldTargetKind::Folder,
            HoldTarget::Drive(_) => HoldTargetKind::Drive,
            HoldTarget::User(_) => HoldTargetKind::User,
        }
    }

    /// The node the target is on; `None` for a user.
    pub fn node(&self) -> Option<NodeId> {
        match self {
            HoldTarget::File(node) | HoldTarget::Folder(node) | HoldTarget::Drive(node) => {
                Some(*node)
            }
            HoldTarget::User(_) => None,
        }
    }

    /// The held user; `None` for a node.
    pub fn user(&self) -> Option<&SubjectId> {
        match self {
            HoldTarget::User(subject) => Some(subject),
            _ => None,
        }
    }
}

/// A target as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldTarget {
    pub target: HoldTarget,
    /// Added by a move out of a held folder, not by a person.
    pub derived: bool,
    /// `None`: derived by a system action (the purge, a compensation).
    pub added_by: Option<SubjectId>,
    pub added_at: Timestamp,
}

/// Who lifted a hold, when and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldRelease {
    pub by: SubjectId,
    /// The database's time.
    pub at: Timestamp,
    pub reason: String,
}

/// A hold. It is never deleted and, once lifted, never active again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegalHold {
    pub id: HoldId,
    pub tenant: TenantId,
    pub name: String,
    pub reason: String,
    pub placed_by: SubjectId,
    pub placed_at: Timestamp,
    /// `None` while active.
    pub release: Option<HoldRelease>,
}

impl LegalHold {
    pub const MAX_NAME: usize = 200;
    pub const MAX_REASON: usize = 2000;

    pub fn is_active(&self) -> bool {
        self.release.is_none()
    }

    /// Whether the hold stops `deletion` of what it covers at `now`.
    pub fn stops(&self, deletion: Deletion, now: Timestamp) -> bool {
        match (&self.release, deletion) {
            (None, _) => true,
            (Some(_), Deletion::Requested) => false,
            (Some(release), Deletion::Automatic) => release.at > now - RELEASE_GRACE,
        }
    }

    /// Trims a hold's name and checks its length.
    pub fn parse_name(name: &str) -> Result<String, DomainError> {
        bounded(name, Self::MAX_NAME).ok_or(DomainError::InvalidLegalHold(
            "a legal hold's name is 1 to 200 characters",
        ))
    }

    /// Trims the reason to place or lift a hold and checks its length.
    pub fn parse_reason(reason: &str) -> Result<String, DomainError> {
        bounded(reason, Self::MAX_REASON).ok_or(DomainError::InvalidLegalHold(
            "a reason is required, of at most 2000 characters",
        ))
    }
}

fn bounded(text: &str, max: usize) -> Option<String> {
    let text = text.trim();
    let storable = !text.is_empty() && text.chars().count() <= max && !text.contains('\0');
    storable.then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;
    use uuid::Uuid;

    use super::*;
    use crate::node::tests::root;

    fn node(kind: NodeKind) -> Node {
        Node {
            parent: Some(NodeId::from_uuid(Uuid::from_u128(1))),
            depth: 1,
            kind,
            ..root()
        }
    }

    #[test]
    fn a_node_is_held_as_what_it_is() {
        let drive = root();
        assert_eq!(HoldTarget::of_node(&drive), Ok(HoldTarget::Drive(drive.id)));
        let folder = node(NodeKind::Folder);
        assert_eq!(
            HoldTarget::of_node(&folder),
            Ok(HoldTarget::Folder(folder.id))
        );
        let file = node(NodeKind::File);
        assert_eq!(HoldTarget::of_node(&file), Ok(HoldTarget::File(file.id)));
        let shortcut = node(NodeKind::Shortcut { target: file.id });
        assert!(HoldTarget::of_node(&shortcut).is_err());
    }

    #[test]
    fn targets_name_a_node_or_a_user_and_their_kinds_parse_back() {
        let id = NodeId::from_uuid(Uuid::from_u128(7));
        let alice = SubjectId::new("alice");
        for (target, kind) in [
            (HoldTarget::File(id), "file"),
            (HoldTarget::Folder(id), "folder"),
            (HoldTarget::Drive(id), "drive"),
        ] {
            assert_eq!(target.kind().as_str(), kind);
            assert_eq!((target.node(), target.user()), (Some(id), None));
        }
        let user = HoldTarget::User(alice.clone());
        assert_eq!(user.kind().as_str(), "user");
        assert_eq!((user.node(), user.user()), (None, Some(&alice)));
        for kind in HoldTargetKind::ALL {
            assert_eq!(HoldTargetKind::parse(kind.as_str()), Some(*kind));
        }
    }

    #[test]
    fn a_lifted_hold_stops_automatic_deletion_for_seven_days() {
        let mut hold = LegalHold {
            id: HoldId::from_uuid(Uuid::from_u128(1)),
            tenant: TenantId::from_uuid(Uuid::from_u128(2)),
            name: "Case 7".into(),
            reason: "litigation".into(),
            placed_by: SubjectId::new("admin"),
            placed_at: datetime!(2026-01-01 00:00 UTC),
            release: None,
        };
        let lifted = datetime!(2026-12-01 00:00 UTC);
        assert!(hold.is_active());
        assert!(hold.stops(Deletion::Requested, lifted));
        assert!(hold.stops(Deletion::Automatic, lifted));

        hold.release = Some(HoldRelease {
            by: SubjectId::new("admin"),
            at: lifted,
            reason: "settled".into(),
        });
        assert!(!hold.is_active());
        assert!(!hold.stops(Deletion::Requested, lifted));
        let last_moment = datetime!(2026-12-07 23:59:59 UTC);
        assert!(hold.stops(Deletion::Automatic, last_moment));
        assert!(!hold.stops(Deletion::Automatic, datetime!(2026-12-08 00:00 UTC)));
    }

    #[test]
    fn names_and_reasons_are_trimmed_required_and_bounded() {
        assert_eq!(LegalHold::parse_name("  Case 7 ").unwrap(), "Case 7");
        assert!(LegalHold::parse_name(" \n").is_err());
        assert!(LegalHold::parse_name(&"é".repeat(200)).is_ok());
        assert!(LegalHold::parse_name(&"é".repeat(201)).is_err());
        assert!(LegalHold::parse_name("a\0b").is_err());
        assert!(LegalHold::parse_reason("").is_err());
        assert!(LegalHold::parse_reason(&"x".repeat(2000)).is_ok());
        assert!(LegalHold::parse_reason(&"x".repeat(2001)).is_err());
    }
}
