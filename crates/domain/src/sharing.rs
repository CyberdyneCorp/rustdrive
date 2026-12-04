//! Sharing: who a node is shared with, in which role, and the rules on grants.
//!
//! A grant gives a [`Subject`] (user, group or organization) a [`ShareRole`] on a file or folder.
//! The role is written to the `ReBAC` graph as one relation (see [`crate::rebac`]) and kept in
//! Postgres as a [`Grant`] row, so grants can be listed and revoked without asking the graph.

use std::fmt;
use std::str::FromStr;

use crate::Timestamp;
use crate::access::{Access, UnknownName};
use crate::error::DomainError;
use crate::ids::{GroupId, NodeId, OrgId, PermissionId, SubjectId, TenantId};
use crate::tenant::Tenant;

/// Who a node can be shared with.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Subject {
    /// A user, by identity-provider subject.
    User(SubjectId),
    /// A group of the tenant (decision B5).
    Group(GroupId),
    /// A whole organization: in practice the tenant's own.
    Org(OrgId),
}

impl Subject {
    pub fn kind(&self) -> SubjectKind {
        match self {
            Subject::User(_) => SubjectKind::User,
            Subject::Group(_) => SubjectKind::Group,
            Subject::Org(_) => SubjectKind::Org,
        }
    }

    /// The subject's identifier as text (subject, group UUID or organization ID).
    pub fn id_text(&self) -> String {
        match self {
            Subject::User(id) => id.to_string(),
            Subject::Group(id) => id.to_string(),
            Subject::Org(id) => id.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SubjectKind {
    User,
    Group,
    Org,
}

impl SubjectKind {
    pub const ALL: [SubjectKind; 3] = [SubjectKind::User, SubjectKind::Group, SubjectKind::Org];

    /// Wire and database name.
    pub fn as_str(self) -> &'static str {
        match self {
            SubjectKind::User => "user",
            SubjectKind::Group => "group",
            SubjectKind::Org => "org",
        }
    }

    /// The roles a subject of this kind can hold (sharing spec).
    pub fn allowed_roles(self) -> &'static [ShareRole] {
        match self {
            SubjectKind::User => &ShareRole::ALL,
            SubjectKind::Group => &[ShareRole::Viewer, ShareRole::Editor],
            SubjectKind::Org => &[ShareRole::Viewer],
        }
    }
}

/// What a tenant-scoped lookup found about a subject named in a request: the tenant it
/// belongs to. Built only by repositories and directory ports that read the subject within a
/// tenant (the group repository, the tenant's member directory); never from request input.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SubjectRecord {
    pub tenant: TenantId,
    pub subject: Subject,
}

/// A subject together with the tenant it belongs to. Every relationship and check compares it
/// with the object's tenant before reaching a port (task 2.6).
///
/// The fields are private and there are three ways to get one, each tied to where the tenant
/// comes from, so a request cannot pair the caller's tenant with another tenant's group:
/// [`ScopedSubject::caller`] (the verified token), [`ScopedSubject::org_of`] (the tenant
/// record) and [`ScopedSubject::resolve`] (a tenant-scoped lookup). Pyloros object ids do not
/// encode the tenant, so this is what keeps another tenant's group out of the graph.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScopedSubject {
    tenant: TenantId,
    subject: Subject,
}

impl ScopedSubject {
    /// The authenticated caller, in the tenant their verified token was resolved to. Use only
    /// with a request context's own tenant and subject.
    pub fn caller(tenant: TenantId, user: SubjectId) -> Self {
        Self {
            tenant,
            subject: Subject::User(user),
        }
    }

    /// The organization a tenant is.
    pub fn org_of(tenant: &Tenant) -> Self {
        Self {
            tenant: tenant.id,
            subject: Subject::Org(tenant.org.clone()),
        }
    }

    /// A subject named in a request (a grantee user, a group), as a tenant-scoped lookup in
    /// `tenant` found it. Unknown subjects and subjects of another tenant fail alike with
    /// [`DomainError::CrossTenant`] (422 `invalid_subject`), so the answer reveals nothing.
    pub fn resolve(tenant: TenantId, found: Option<SubjectRecord>) -> Result<Self, DomainError> {
        match found {
            Some(record) if record.tenant == tenant => Ok(Self {
                tenant,
                subject: record.subject,
            }),
            _ => Err(DomainError::CrossTenant),
        }
    }

    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub fn subject(&self) -> &Subject {
        &self.subject
    }

    pub fn into_subject(self) -> Subject {
        self.subject
    }

    /// Fails with [`DomainError::CrossTenant`] unless the subject belongs to `tenant`.
    pub fn ensure_in(&self, tenant: TenantId) -> Result<(), DomainError> {
        if self.tenant == tenant {
            Ok(())
        } else {
            Err(DomainError::CrossTenant)
        }
    }
}

/// The role a grant gives (sharing spec). Ordered weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShareRole {
    Viewer,
    Commenter,
    Editor,
    Owner,
}

impl ShareRole {
    pub const ALL: [ShareRole; 4] = [
        ShareRole::Viewer,
        ShareRole::Commenter,
        ShareRole::Editor,
        ShareRole::Owner,
    ];

    /// The access level the role grants (decision B2).
    pub fn access(self) -> Access {
        match self {
            ShareRole::Viewer => Access::Read,
            ShareRole::Commenter => Access::Comment,
            ShareRole::Editor => Access::Write,
            ShareRole::Owner => Access::Manage,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ShareRole::Viewer => "viewer",
            ShareRole::Commenter => "commenter",
            ShareRole::Editor => "editor",
            ShareRole::Owner => "owner",
        }
    }

    /// Fails with [`DomainError::InvalidRoleForSubject`] naming the allowed roles.
    pub fn ensure_allowed_for(self, kind: SubjectKind) -> Result<(), DomainError> {
        let allowed = kind.allowed_roles();
        if allowed.contains(&self) {
            Ok(())
        } else {
            Err(DomainError::InvalidRoleForSubject {
                subject: kind.as_str(),
                allowed,
            })
        }
    }
}

impl FromStr for ShareRole {
    type Err = UnknownName;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        ShareRole::ALL
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| UnknownName(s.to_owned()))
    }
}

impl fmt::Display for ShareRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A direct grant on a node (a row of `permissions`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub id: PermissionId,
    pub tenant: TenantId,
    pub node: NodeId,
    pub subject: Subject,
    pub role: ShareRole,
    pub granted_by: SubjectId,
    pub granted_at: Timestamp,
}

impl Grant {
    /// A new grant of `role` on `node` to `subject`, checked against the subject's tenant and
    /// the roles its kind may hold.
    pub fn new(
        id: PermissionId,
        node: (TenantId, NodeId),
        subject: ScopedSubject,
        role: ShareRole,
        by: (SubjectId, Timestamp),
    ) -> Result<Grant, DomainError> {
        let (tenant, node) = node;
        subject.ensure_in(tenant)?;
        role.ensure_allowed_for(subject.subject().kind())?;
        Ok(Grant {
            id,
            tenant,
            node,
            subject: subject.into_subject(),
            role,
            granted_by: by.0,
            granted_at: by.1,
        })
    }
}

/// The last-owner rule: a personal-drive node keeps at least one owner (user grants may give
/// `owner` to several users; transfer-ownership moves one). Changing `current` to
/// `new` (`None` revokes) fails when it would remove the node's only owner grant. Shared-drive
/// nodes are owned by the drive, whose organizers manage them, so the rule does not apply.
pub fn ensure_owner_remains(
    current: ShareRole,
    new: Option<ShareRole>,
    owners: usize,
    personal_drive: bool,
) -> Result<(), DomainError> {
    let loses_owner = current == ShareRole::Owner && new != Some(ShareRole::Owner);
    if personal_drive && loses_owner && owners <= 1 {
        Err(DomainError::LastOwner)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn tenant(n: u128) -> TenantId {
        TenantId::from_uuid(Uuid::from_u128(n))
    }

    fn scoped(t: TenantId, subject: Subject) -> ScopedSubject {
        ScopedSubject::resolve(t, Some(SubjectRecord { tenant: t, subject })).unwrap()
    }

    fn grant(subject: ScopedSubject, role: ShareRole) -> Result<Grant, DomainError> {
        Grant::new(
            PermissionId::from_uuid(Uuid::from_u128(1)),
            (tenant(0xA), NodeId::from_uuid(Uuid::from_u128(2))),
            subject,
            role,
            (SubjectId::new("owner"), time::OffsetDateTime::UNIX_EPOCH),
        )
    }

    #[test]
    fn roles_map_to_access_levels_in_order() {
        let levels: Vec<Access> = ShareRole::ALL.iter().map(|r| r.access()).collect();
        assert_eq!(levels, Access::ALL);
        for r in ShareRole::ALL {
            assert_eq!(r.as_str().parse::<ShareRole>().unwrap(), r);
        }
        assert!("admin".parse::<ShareRole>().is_err());
    }

    #[test]
    fn groups_and_organizations_hold_only_some_roles() {
        let group = scoped(tenant(0xA), Subject::Group(GroupId::from_uuid(Uuid::nil())));
        assert!(grant(group.clone(), ShareRole::Editor).is_ok());
        let err = grant(group, ShareRole::Owner).unwrap_err();
        assert_eq!(
            err.to_string(),
            "a group can be granted only: viewer, editor"
        );

        let org = scoped(tenant(0xA), Subject::Org(OrgId::new("acme")));
        assert!(grant(org.clone(), ShareRole::Viewer).is_ok());
        assert!(matches!(
            grant(org, ShareRole::Editor),
            Err(DomainError::InvalidRoleForSubject { subject: "org", .. })
        ));
    }

    #[test]
    fn a_subject_of_another_tenant_cannot_be_granted() {
        let outsider = ScopedSubject::caller(tenant(0xB), SubjectId::new("u"));
        assert_eq!(
            grant(outsider, ShareRole::Viewer),
            Err(DomainError::CrossTenant)
        );
    }

    #[test]
    fn a_requested_subject_resolves_only_from_a_lookup_in_the_same_tenant() {
        let group = Subject::Group(GroupId::from_uuid(Uuid::from_u128(7)));
        let theirs = SubjectRecord {
            tenant: tenant(0xB),
            subject: group.clone(),
        };
        assert_eq!(
            ScopedSubject::resolve(tenant(0xA), Some(theirs)),
            Err(DomainError::CrossTenant)
        );
        assert_eq!(
            ScopedSubject::resolve(tenant(0xA), None),
            Err(DomainError::CrossTenant),
            "unknown answers like foreign"
        );
        let ours = scoped(tenant(0xA), group.clone());
        assert_eq!((ours.tenant(), ours.subject()), (tenant(0xA), &group));
    }

    #[test]
    fn the_last_owner_cannot_be_removed_or_downgraded() {
        use ShareRole::{Editor, Owner};
        assert_eq!(
            ensure_owner_remains(Owner, Some(Editor), 1, true),
            Err(DomainError::LastOwner)
        );
        assert_eq!(
            ensure_owner_remains(Owner, None, 1, true),
            Err(DomainError::LastOwner)
        );
        assert!(ensure_owner_remains(Owner, Some(Owner), 1, true).is_ok());
        assert!(ensure_owner_remains(Owner, None, 2, true).is_ok());
        assert!(ensure_owner_remains(Editor, None, 1, true).is_ok());
        assert!(
            ensure_owner_remains(Owner, None, 1, false).is_ok(),
            "drive organizers manage shared-drive nodes"
        );
    }
}
