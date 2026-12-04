//! The `ReBAC` vocabulary of design D-2.2: object types, relations, relationships and checks.
//!
//! Every value that reaches the `ReBAC` port is built here, and every constructor compares the
//! tenants of subject and object first. A cross-tenant relationship or check therefore cannot
//! be expressed, and is rejected before any port call (task 2.6).
//!
//! The model, as installed in Pyloros (`deploy/pyloros/rebac-model.json`):
//!
//! | Type | Relations | Permissions |
//! | --- | --- | --- |
//! | `group` | `member: [user]` | `member` |
//! | `drive` | `organizer`, `member: [user]`, `member_group: [group]`, `org: [organization]` | organizer ⇒ all four; member, member group, org ⇒ `read` |
//! | `folder`, `file` | `parent: [folder, drive]`, `owner`, `editor`, `commenter`, `viewer: [user]`, `editor_group`, `viewer_group: [group]`, `viewer_org: [organization]` | the role's level and every weaker one, plus the same permission `via parent` |

use std::collections::BTreeSet;

use uuid::Uuid;

use crate::access::Access;
use crate::drive::DriveRole;
use crate::error::DomainError;
use crate::ids::{DriveId, GroupId, NodeId, OrgId, SubjectId, TenantId};
use crate::node::{Node, NodeKind};
use crate::sharing::{ScopedSubject, ShareRole, Subject, SubjectKind};

/// Most checks in one bulk request.
pub const MAX_BULK_CHECKS: usize = 100;
/// Most operations in one relationship write.
pub const MAX_WRITE_OPS: usize = 100;
/// Largest page of `lookup_resources`.
pub const MAX_LOOKUP_PAGE: u32 = 1000;
/// Most candidate rows a listing reads per request (shared-with-me); past it the answer says it
/// is truncated.
pub const MAX_LOOKUP_RESULTS: usize = 10_000;
/// Relationship hops a check follows before it answers "undetermined" (503, never a denial).
pub const MAX_HOPS: u32 = 16;

/// The object types of the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ObjectType {
    Drive,
    Folder,
    File,
    Group,
}

impl ObjectType {
    pub const ALL: [ObjectType; 4] = [
        ObjectType::Drive,
        ObjectType::Folder,
        ObjectType::File,
        ObjectType::Group,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ObjectType::Drive => "drive",
            ObjectType::Folder => "folder",
            ObjectType::File => "file",
            ObjectType::Group => "group",
        }
    }

    /// Folders and files: the types grants and `parent` relations are written on.
    pub fn is_node(self) -> bool {
        matches!(self, ObjectType::Folder | ObjectType::File)
    }
}

/// One object of the graph, always in a tenant. The fields are private: an object is built
/// from a tenant-scoped id, or from a lookup's answer in the lookup's tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectRef {
    tenant: TenantId,
    ty: ObjectType,
    id: Uuid,
}

impl ObjectRef {
    pub fn drive(tenant: TenantId, id: DriveId) -> Self {
        Self::new(tenant, ObjectType::Drive, id.as_uuid())
    }

    pub fn folder(tenant: TenantId, id: NodeId) -> Self {
        Self::new(tenant, ObjectType::Folder, id.as_uuid())
    }

    pub fn file(tenant: TenantId, id: NodeId) -> Self {
        Self::new(tenant, ObjectType::File, id.as_uuid())
    }

    pub fn group(tenant: TenantId, id: GroupId) -> Self {
        Self::new(tenant, ObjectType::Group, id.as_uuid())
    }

    /// A node as the model sees it: folders are `folder`, files and shortcuts are `file`.
    pub fn node(node: &Node) -> Self {
        Self::node_of_kind(node.tenant, node.id, node.kind)
    }

    pub fn node_of_kind(tenant: TenantId, id: NodeId, kind: NodeKind) -> Self {
        match kind {
            NodeKind::Folder => Self::folder(tenant, id),
            NodeKind::File | NodeKind::Shortcut { .. } => Self::file(tenant, id),
        }
    }

    /// An object `lookup` answered with: of the lookup's type, labelled with the lookup's
    /// tenant. The label is not a check: the backend's graph spans tenants, so the id must be
    /// re-scoped against Postgres before use.
    pub fn found_by(lookup: &Lookup, id: Uuid) -> Self {
        Self::new(lookup.tenant, lookup.ty, id)
    }

    fn new(tenant: TenantId, ty: ObjectType, id: Uuid) -> Self {
        Self { tenant, ty, id }
    }

    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub fn ty(&self) -> ObjectType {
        self.ty
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    fn ensure_same_tenant(&self, other: TenantId) -> Result<(), DomainError> {
        if self.tenant == other {
            Ok(())
        } else {
            Err(DomainError::CrossTenant)
        }
    }
}

/// The relations of the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Relation {
    /// `drive`: manages everything in it.
    Organizer,
    /// `drive` (reads everything in it) and `group` (belongs to it).
    Member,
    /// `drive`: every member of the group reads the drive.
    MemberGroup,
    /// `drive`: every member of the organization reads the drive.
    Org,
    /// `folder`, `file`: the containing folder or drive.
    Parent,
    Owner,
    Editor,
    Commenter,
    Viewer,
    EditorGroup,
    ViewerGroup,
    ViewerOrg,
}

impl Relation {
    pub fn as_str(self) -> &'static str {
        match self {
            Relation::Organizer => "organizer",
            Relation::Member => "member",
            Relation::MemberGroup => "member_group",
            Relation::Org => "org",
            Relation::Parent => "parent",
            Relation::Owner => "owner",
            Relation::Editor => "editor",
            Relation::Commenter => "commenter",
            Relation::Viewer => "viewer",
            Relation::EditorGroup => "editor_group",
            Relation::ViewerGroup => "viewer_group",
            Relation::ViewerOrg => "viewer_org",
        }
    }

    /// The relation a grant of `role` to a subject of `kind` writes on a folder or file.
    fn of_grant(role: ShareRole, kind: SubjectKind) -> Result<Relation, DomainError> {
        role.ensure_allowed_for(kind)?;
        Ok(match (kind, role) {
            (SubjectKind::User, ShareRole::Owner) => Relation::Owner,
            (SubjectKind::User, ShareRole::Editor) => Relation::Editor,
            (SubjectKind::User, ShareRole::Commenter) => Relation::Commenter,
            (SubjectKind::User, ShareRole::Viewer) => Relation::Viewer,
            (SubjectKind::Group, ShareRole::Editor) => Relation::EditorGroup,
            (SubjectKind::Group, _) => Relation::ViewerGroup,
            (SubjectKind::Org, _) => Relation::ViewerOrg,
        })
    }
}

/// The subject end of a relationship: a user, an organization, or another object (a group, or
/// the parent folder or drive).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RelSubject {
    User(SubjectId),
    Org(OrgId),
    Object(ObjectRef),
}

impl RelSubject {
    fn of(subject: &ScopedSubject) -> RelSubject {
        match subject.subject() {
            Subject::User(id) => RelSubject::User(id.clone()),
            Subject::Group(id) => RelSubject::Object(ObjectRef::group(subject.tenant(), *id)),
            Subject::Org(id) => RelSubject::Org(id.clone()),
        }
    }
}

/// One relationship `object#relation@subject`. Only the constructors below build one, each
/// after checking that subject and object are in the same tenant.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Relationship {
    object: ObjectRef,
    relation: Relation,
    subject: RelSubject,
}

impl Relationship {
    /// A grant of `role` on a folder or file to `subject`.
    pub fn grant(
        object: ObjectRef,
        role: ShareRole,
        subject: &ScopedSubject,
    ) -> Result<Self, DomainError> {
        subject.ensure_in(object.tenant)?;
        ensure_node(object)?;
        let relation = Relation::of_grant(role, subject.subject().kind())?;
        Ok(Self::new(object, relation, RelSubject::of(subject)))
    }

    /// `child` sits in `parent` (a folder or a drive).
    pub fn parent(child: ObjectRef, parent: ObjectRef) -> Result<Self, DomainError> {
        child.ensure_same_tenant(parent.tenant)?;
        ensure_node(child)?;
        if !matches!(parent.ty, ObjectType::Folder | ObjectType::Drive) {
            return Err(DomainError::RebacRequest("a parent is a folder or a drive"));
        }
        Ok(Self::new(
            child,
            Relation::Parent,
            RelSubject::Object(parent),
        ))
    }

    /// Drive membership: users are organizers or members; groups and the organization are
    /// members only.
    pub fn drive_role(
        drive: ObjectRef,
        role: DriveRole,
        subject: &ScopedSubject,
    ) -> Result<Self, DomainError> {
        subject.ensure_in(drive.tenant)?;
        if drive.ty != ObjectType::Drive {
            return Err(DomainError::RebacRequest(
                "drive roles are written on drives",
            ));
        }
        let relation = match (subject.subject().kind(), role) {
            (SubjectKind::User, DriveRole::Organizer) => Relation::Organizer,
            (SubjectKind::User, DriveRole::Member) => Relation::Member,
            (SubjectKind::Group, DriveRole::Member) => Relation::MemberGroup,
            (SubjectKind::Org, DriveRole::Member) => Relation::Org,
            _ => return Err(DomainError::RebacRequest("only users organize a drive")),
        };
        Ok(Self::new(drive, relation, RelSubject::of(subject)))
    }

    /// `user` belongs to `group`.
    pub fn group_member(group: ObjectRef, user: &ScopedSubject) -> Result<Self, DomainError> {
        user.ensure_in(group.tenant)?;
        let Subject::User(_) = user.subject() else {
            return Err(DomainError::RebacRequest("only users are group members"));
        };
        if group.ty != ObjectType::Group {
            return Err(DomainError::RebacRequest("members are written on groups"));
        }
        Ok(Self::new(group, Relation::Member, RelSubject::of(user)))
    }

    fn new(object: ObjectRef, relation: Relation, subject: RelSubject) -> Self {
        Self {
            object,
            relation,
            subject,
        }
    }

    pub fn object(&self) -> ObjectRef {
        self.object
    }

    pub fn relation(&self) -> Relation {
        self.relation
    }

    pub fn subject(&self) -> &RelSubject {
        &self.subject
    }
}

fn ensure_node(object: ObjectRef) -> Result<(), DomainError> {
    if object.ty.is_node() {
        Ok(())
    } else {
        Err(DomainError::RebacRequest(
            "grants are written on folders and files",
        ))
    }
}

/// One change of the graph.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RelationshipOp {
    Write(Relationship),
    Delete(Relationship),
}

impl RelationshipOp {
    pub fn relationship(&self) -> &Relationship {
        match self {
            RelationshipOp::Write(r) | RelationshipOp::Delete(r) => r,
        }
    }
}

/// 1 to [`MAX_WRITE_OPS`] operations applied atomically, never writing and deleting the same
/// relationship (Pyloros' batch rules). All operations are in one tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipBatch {
    tenant: TenantId,
    ops: Vec<RelationshipOp>,
}

impl RelationshipBatch {
    pub fn new(ops: Vec<RelationshipOp>) -> Result<Self, DomainError> {
        let Some(first) = ops.first() else {
            return Err(DomainError::RebacRequest("a batch needs an operation"));
        };
        if ops.len() > MAX_WRITE_OPS {
            return Err(DomainError::RebacRequest(
                "a batch holds at most 100 operations",
            ));
        }
        let tenant = first.relationship().object.tenant;
        if ops
            .iter()
            .any(|op| op.relationship().object.tenant != tenant)
        {
            return Err(DomainError::CrossTenant);
        }
        if contradictory(&ops) {
            return Err(DomainError::RebacRequest(
                "a batch cannot write and delete the same relationship",
            ));
        }
        Ok(Self { tenant, ops })
    }

    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub fn ops(&self) -> &[RelationshipOp] {
        &self.ops
    }

    /// The batch that undoes this one: every write becomes a delete and every delete a write.
    /// It compensates a delivery whose outcome is unknown (a timeout may have landed), D-2.4.
    #[must_use]
    pub fn inverse(&self) -> Self {
        let ops = self
            .ops
            .iter()
            .map(|op| match op {
                RelationshipOp::Write(r) => RelationshipOp::Delete(r.clone()),
                RelationshipOp::Delete(r) => RelationshipOp::Write(r.clone()),
            })
            .collect();
        Self {
            tenant: self.tenant,
            ops,
        }
    }

    /// The objects the batch changes. Two batches that share one are delivered in commit
    /// order (D-2.4).
    pub fn objects(&self) -> BTreeSet<ObjectRef> {
        self.ops.iter().map(|op| op.relationship().object).collect()
    }

    /// Whether this batch and `other` change a common object.
    pub fn overlaps(&self, other: &RelationshipBatch) -> bool {
        let mine = self.objects();
        other
            .ops
            .iter()
            .any(|op| mine.contains(&op.relationship().object))
    }
}

fn contradictory(ops: &[RelationshipOp]) -> bool {
    let written: Vec<&Relationship> = ops
        .iter()
        .filter_map(|op| match op {
            RelationshipOp::Write(r) => Some(r),
            RelationshipOp::Delete(_) => None,
        })
        .collect();
    ops.iter().any(|op| match op {
        RelationshipOp::Delete(r) => written.contains(&r),
        RelationshipOp::Write(_) => false,
    })
}

/// "May `user` of `tenant` have `permission` on `object`?" Checks are asked for users only,
/// as Pyloros answers them. Only [`Check::new`] and [`BulkCheck::checks`] build one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Check {
    tenant: TenantId,
    user: SubjectId,
    permission: Access,
    object: ObjectRef,
}

impl Check {
    /// `tenant` is the caller's tenant; an object of another tenant is rejected here.
    pub fn new(
        tenant: TenantId,
        user: SubjectId,
        permission: Access,
        object: ObjectRef,
    ) -> Result<Self, DomainError> {
        object.ensure_same_tenant(tenant)?;
        Ok(Self {
            tenant,
            user,
            permission,
            object,
        })
    }

    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub fn user(&self) -> &SubjectId {
        &self.user
    }

    pub fn permission(&self) -> Access {
        self.permission
    }

    pub fn object(&self) -> ObjectRef {
        self.object
    }
}

/// 1 to [`MAX_BULK_CHECKS`] checks for one user, answered in input order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkCheck {
    tenant: TenantId,
    user: SubjectId,
    items: Vec<(ObjectRef, Access)>,
}

impl BulkCheck {
    pub fn new(
        tenant: TenantId,
        user: SubjectId,
        items: Vec<(ObjectRef, Access)>,
    ) -> Result<Self, DomainError> {
        if items.is_empty() || items.len() > MAX_BULK_CHECKS {
            return Err(DomainError::RebacRequest(
                "a bulk check holds 1 to 100 items",
            ));
        }
        for (object, _) in &items {
            object.ensure_same_tenant(tenant)?;
        }
        Ok(Self {
            tenant,
            user,
            items,
        })
    }

    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub fn user(&self) -> &SubjectId {
        &self.user
    }

    pub fn items(&self) -> &[(ObjectRef, Access)] {
        &self.items
    }

    /// The same request as single checks.
    pub fn checks(&self) -> impl Iterator<Item = Check> + '_ {
        self.items.iter().map(|(object, permission)| Check {
            tenant: self.tenant,
            user: self.user.clone(),
            permission: *permission,
            object: *object,
        })
    }
}

/// "Which objects of type `ty` in `tenant` may `user` have `permission` on?" Answers are
/// built with [`ObjectRef::found_by`], so they are in the lookup's tenant.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Lookup {
    tenant: TenantId,
    user: SubjectId,
    ty: ObjectType,
    permission: Access,
}

impl Lookup {
    pub fn new(tenant: TenantId, user: SubjectId, ty: ObjectType, permission: Access) -> Self {
        Self {
            tenant,
            user,
            ty,
            permission,
        }
    }

    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub fn user(&self) -> &SubjectId {
        &self.user
    }

    pub fn ty(&self) -> ObjectType {
        self.ty
    }

    pub fn permission(&self) -> Access {
        self.permission
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sharing::SubjectRecord;

    fn tenant(n: u128) -> TenantId {
        TenantId::from_uuid(Uuid::from_u128(n))
    }

    fn file(t: TenantId) -> ObjectRef {
        ObjectRef::file(t, NodeId::from_uuid(Uuid::from_u128(1)))
    }

    fn user(t: TenantId, name: &str) -> ScopedSubject {
        ScopedSubject::caller(t, SubjectId::new(name))
    }

    fn scoped(t: TenantId, subject: Subject) -> ScopedSubject {
        ScopedSubject::resolve(t, Some(SubjectRecord { tenant: t, subject })).unwrap()
    }

    #[test]
    fn grants_write_the_relation_of_role_and_subject_kind() {
        let a = tenant(0xA);
        let r = Relationship::grant(file(a), ShareRole::Commenter, &user(a, "u")).unwrap();
        assert_eq!(r.relation(), Relation::Commenter);
        assert_eq!(r.subject(), &RelSubject::User(SubjectId::new("u")));

        let group = GroupId::from_uuid(Uuid::from_u128(7));
        let g = scoped(a, Subject::Group(group));
        let r = Relationship::grant(file(a), ShareRole::Editor, &g).unwrap();
        assert_eq!(r.relation(), Relation::EditorGroup);
        assert_eq!(r.subject(), &RelSubject::Object(ObjectRef::group(a, group)));

        let org = scoped(a, Subject::Org(OrgId::new("acme")));
        let r = Relationship::grant(file(a), ShareRole::Viewer, &org).unwrap();
        assert_eq!(r.relation(), Relation::ViewerOrg);
        assert!(Relationship::grant(file(a), ShareRole::Owner, &org).is_err());
    }

    #[test]
    fn every_constructor_rejects_another_tenant() {
        let (a, b) = (tenant(0xA), tenant(0xB));
        let drive = ObjectRef::drive(a, DriveId::from_uuid(Uuid::nil()));
        let group = ObjectRef::group(a, GroupId::from_uuid(Uuid::nil()));
        let theirs = user(b, "u");
        assert_eq!(
            Relationship::grant(file(a), ShareRole::Viewer, &theirs),
            Err(DomainError::CrossTenant)
        );
        assert_eq!(
            Relationship::parent(
                file(a),
                ObjectRef::drive(b, DriveId::from_uuid(Uuid::nil()))
            ),
            Err(DomainError::CrossTenant)
        );
        assert_eq!(
            Relationship::drive_role(drive, DriveRole::Member, &theirs),
            Err(DomainError::CrossTenant)
        );
        assert_eq!(
            Relationship::group_member(group, &theirs),
            Err(DomainError::CrossTenant)
        );
        assert_eq!(
            Check::new(b, SubjectId::new("u"), Access::Read, file(a)),
            Err(DomainError::CrossTenant)
        );
        assert_eq!(
            BulkCheck::new(b, SubjectId::new("u"), vec![(file(a), Access::Read)]),
            Err(DomainError::CrossTenant)
        );
    }

    #[test]
    fn parents_are_folders_or_drives() {
        let a = tenant(0xA);
        let folder = ObjectRef::folder(a, NodeId::from_uuid(Uuid::from_u128(2)));
        let r = Relationship::parent(file(a), folder).unwrap();
        assert_eq!(r.relation(), Relation::Parent);
        assert!(Relationship::parent(file(a), file(a)).is_err());
        let drive = ObjectRef::drive(a, DriveId::from_uuid(Uuid::nil()));
        assert!(Relationship::parent(drive, folder).is_err());
    }

    #[test]
    fn drive_roles_follow_the_subject_kind() {
        let a = tenant(0xA);
        let drive = ObjectRef::drive(a, DriveId::from_uuid(Uuid::nil()));
        let org = scoped(a, Subject::Org(OrgId::new("acme")));
        assert_eq!(
            Relationship::drive_role(drive, DriveRole::Member, &org)
                .unwrap()
                .relation(),
            Relation::Org
        );
        assert!(Relationship::drive_role(drive, DriveRole::Organizer, &org).is_err());
        assert_eq!(
            Relationship::drive_role(drive, DriveRole::Organizer, &user(a, "o"))
                .unwrap()
                .relation(),
            Relation::Organizer
        );
    }

    #[test]
    fn batches_hold_one_to_a_hundred_consistent_operations() {
        let a = tenant(0xA);
        assert!(RelationshipBatch::new(Vec::new()).is_err());
        let ops: Vec<_> = (0..=MAX_WRITE_OPS)
            .map(|i| {
                let u = user(a, &format!("u{i}"));
                RelationshipOp::Write(Relationship::grant(file(a), ShareRole::Viewer, &u).unwrap())
            })
            .collect();
        assert!(RelationshipBatch::new(ops[..MAX_WRITE_OPS].to_vec()).is_ok());
        assert!(RelationshipBatch::new(ops.clone()).is_err());

        let r = Relationship::grant(file(a), ShareRole::Viewer, &user(a, "u")).unwrap();
        let both = vec![RelationshipOp::Write(r.clone()), RelationshipOp::Delete(r)];
        assert!(RelationshipBatch::new(both).is_err());
    }

    #[test]
    fn the_inverse_batch_undoes_every_operation_and_batches_overlap_by_object() {
        let a = tenant(0xA);
        let granted = Relationship::grant(file(a), ShareRole::Viewer, &user(a, "u")).unwrap();
        let other = ObjectRef::folder(a, NodeId::from_uuid(Uuid::from_u128(2)));
        let revoked = Relationship::grant(other, ShareRole::Editor, &user(a, "v")).unwrap();
        let batch = RelationshipBatch::new(vec![
            RelationshipOp::Write(granted.clone()),
            RelationshipOp::Delete(revoked.clone()),
        ])
        .unwrap();
        let inverse = batch.inverse();
        assert_eq!(
            inverse.ops(),
            [
                RelationshipOp::Delete(granted.clone()),
                RelationshipOp::Write(revoked)
            ]
        );
        assert_eq!(inverse.inverse(), batch);
        assert_eq!(batch.objects(), BTreeSet::from([file(a), other]));

        let same_file = RelationshipBatch::new(vec![RelationshipOp::Delete(granted)]).unwrap();
        assert!(batch.overlaps(&same_file) && same_file.overlaps(&batch));
        let elsewhere = ObjectRef::file(a, NodeId::from_uuid(Uuid::from_u128(3)));
        let r = Relationship::grant(elsewhere, ShareRole::Viewer, &user(a, "u")).unwrap();
        let unrelated = RelationshipBatch::new(vec![RelationshipOp::Write(r)]).unwrap();
        assert!(!batch.overlaps(&unrelated));
    }

    #[test]
    fn bulk_checks_hold_one_to_a_hundred_items() {
        let a = tenant(0xA);
        let u = SubjectId::new("u");
        assert!(BulkCheck::new(a, u.clone(), Vec::new()).is_err());
        let items = vec![(file(a), Access::Read); MAX_BULK_CHECKS + 1];
        assert!(BulkCheck::new(a, u.clone(), items[..MAX_BULK_CHECKS].to_vec()).is_ok());
        assert!(BulkCheck::new(a, u, items).is_err());
    }
}
