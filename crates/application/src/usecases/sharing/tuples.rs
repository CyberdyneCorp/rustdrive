//! The relationships sharing writes (design D-2.2): a grant is one relation on its node
//! (`viewer`, `commenter`, `editor`, `owner`; `viewer_group`, `editor_group`; `viewer_org`), a
//! group membership one `member` relation on the group.

use rustdrive_domain::{
    Grant, GroupMember, NodeKind, ObjectRef, Relationship, RelationshipOp, ScopedSubject, Subject,
    SubjectRecord,
};

use crate::error::AppError;
use crate::outbox::tuples::change;

/// The relationship `grant` writes on its node, a folder or a file (`kind`).
pub fn grant_tuple(grant: &Grant, kind: NodeKind) -> Result<Relationship, AppError> {
    let object = ObjectRef::node_of_kind(grant.tenant, grant.node, kind);
    let subject = in_tenant(grant.tenant, grant.subject.clone())?;
    Ok(Relationship::grant(object, grant.role, &subject)?)
}

/// The `group#member` relationship of `member`.
pub fn member_tuple(member: &GroupMember) -> Result<Relationship, AppError> {
    let group = ObjectRef::group(member.tenant, member.group);
    let user = in_tenant(member.tenant, Subject::User(member.subject.clone()))?;
    Ok(Relationship::group_member(group, &user)?)
}

/// The graph change from `before` to `after` for one subject's grant on one node (`None`: no
/// grant): a delete of the old relation and a write of the new one.
pub fn grant_change(
    before: Option<&Grant>,
    after: Option<&Grant>,
    kind: NodeKind,
) -> Result<Vec<RelationshipOp>, AppError> {
    let tuples = |grant: Option<&Grant>| -> Result<Vec<Relationship>, AppError> {
        grant.map(|g| grant_tuple(g, kind)).into_iter().collect()
    };
    Ok(change(&tuples(before)?, &tuples(after)?))
}

/// A subject read from one of the tenant's own rows (a grant, a membership), so in the tenant.
fn in_tenant(
    tenant: rustdrive_domain::TenantId,
    subject: Subject,
) -> Result<ScopedSubject, AppError> {
    let record = SubjectRecord { tenant, subject };
    Ok(ScopedSubject::resolve(tenant, Some(record))?)
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{
        GroupId, NodeId, OrgId, PermissionId, Relation, ShareRole, SubjectId, TenantId,
    };
    use uuid::Uuid;

    use super::*;

    fn grant(subject: Subject, role: ShareRole) -> Grant {
        Grant {
            id: PermissionId::from_uuid(Uuid::from_u128(1)),
            tenant: TenantId::from_uuid(Uuid::from_u128(0xA)),
            node: NodeId::from_uuid(Uuid::from_u128(2)),
            subject,
            role,
            granted_by: SubjectId::new("o"),
            granted_at: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn each_subject_kind_and_role_has_its_relation() {
        let user = Subject::User(SubjectId::new("u"));
        let group = Subject::Group(GroupId::from_uuid(Uuid::from_u128(3)));
        let org = Subject::Org(OrgId::new("acme"));
        let cases = [
            (user.clone(), ShareRole::Owner, Relation::Owner),
            (user, ShareRole::Commenter, Relation::Commenter),
            (group.clone(), ShareRole::Editor, Relation::EditorGroup),
            (group, ShareRole::Viewer, Relation::ViewerGroup),
            (org, ShareRole::Viewer, Relation::ViewerOrg),
        ];
        for (subject, role, relation) in cases {
            let tuple = grant_tuple(&grant(subject, role), NodeKind::Folder).unwrap();
            assert_eq!(tuple.relation(), relation);
        }
    }

    #[test]
    fn a_role_change_deletes_the_old_relation_and_writes_the_new_one() {
        let user = Subject::User(SubjectId::new("u"));
        let viewer = grant(user.clone(), ShareRole::Viewer);
        let editor = grant(user, ShareRole::Editor);
        let ops = grant_change(Some(&viewer), Some(&editor), NodeKind::File).unwrap();
        assert!(
            matches!(&ops[..], [RelationshipOp::Delete(old), RelationshipOp::Write(new)]
            if old.relation() == Relation::Viewer && new.relation() == Relation::Editor)
        );
        assert_eq!(grant_change(None, None, NodeKind::File).unwrap(), []);
    }
}
