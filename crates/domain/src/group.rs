//! Groups of users (decision B5). Rustdrive owns them: a group is a row in the tenant and a
//! `group` object in the `ReBAC` graph, whose `member` relations Rustdrive writes. Tokens carry
//! no group claims.

use crate::Timestamp;
use crate::ids::{GroupId, SubjectId, TenantId};
use crate::sharing::{Subject, SubjectRecord};

/// Longest group name, in characters.
pub const MAX_GROUP_NAME_CHARS: usize = 255;

/// A group of the tenant. Names are unique within the tenant, compared case-insensitively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: GroupId,
    pub tenant: TenantId,
    pub name: String,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}

impl Group {
    /// The group as a grantee: found in its own tenant, so it resolves only there.
    pub fn record(&self) -> SubjectRecord {
        SubjectRecord {
            tenant: self.tenant,
            subject: Subject::Group(self.id),
        }
    }
}

/// A group with its member count, as listings show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupSummary {
    pub group: Group,
    pub members: u32,
}

/// A user's membership of a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMember {
    pub tenant: TenantId,
    pub group: GroupId,
    pub subject: SubjectId,
    pub added_by: SubjectId,
    pub added_at: Timestamp,
}

/// Whether `name` is a valid group name: 1 to 255 characters, no surrounding whitespace and no
/// control characters.
pub fn valid_group_name(name: &str) -> bool {
    let chars = name.chars().count();
    (1..=MAX_GROUP_NAME_CHARS).contains(&chars)
        && name.trim() == name
        && !name.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_names_are_short_trimmed_and_printable() {
        assert!(valid_group_name("Finance"));
        assert!(valid_group_name(&"é".repeat(255)));
        for bad in ["", " x", "x ", "a\nb", &"x".repeat(256)] {
            assert!(!valid_group_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_group_resolves_as_a_subject_of_its_tenant() {
        let tenant = TenantId::from_uuid(uuid::Uuid::from_u128(1));
        let group = Group {
            id: GroupId::from_uuid(uuid::Uuid::from_u128(2)),
            tenant,
            name: "g".into(),
            created_by: SubjectId::new("a"),
            created_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let record = group.record();
        assert_eq!(record.tenant, tenant);
        assert_eq!(record.subject, Subject::Group(group.id));
    }
}
