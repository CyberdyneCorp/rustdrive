//! Drives and shared-drive membership.

use crate::Timestamp;
use crate::access::Access;
use crate::ids::{DriveId, NodeId, SubjectId, TenantId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveKind {
    /// One per user (never for guests, decision A12), owned by that user.
    Personal { owner: SubjectId },
    /// Organized by its organizers; members get write access.
    Shared,
}

/// A drive. Its tree hangs off `root`, a folder node with no parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    pub id: DriveId,
    pub tenant: TenantId,
    pub kind: DriveKind,
    pub name: String,
    pub root: NodeId,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}

impl Drive {
    pub fn is_personal_of(&self, subject: &SubjectId) -> bool {
        matches!(&self.kind, DriveKind::Personal { owner } if owner == subject)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DriveRole {
    Member,
    Organizer,
}

impl DriveRole {
    /// The phase-1 access rule for shared drives.
    pub fn access(self) -> Access {
        match self {
            DriveRole::Member => Access::Write,
            DriveRole::Organizer => Access::Manage,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DriveRole::Member => "member",
            DriveRole::Organizer => "organizer",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveMember {
    pub tenant: TenantId,
    pub drive: DriveId,
    pub subject: SubjectId,
    pub role: DriveRole,
    pub added_by: SubjectId,
    pub added_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn organizers_manage_and_members_write() {
        assert_eq!(DriveRole::Organizer.access(), Access::Manage);
        assert_eq!(DriveRole::Member.access(), Access::Write);
    }
}
