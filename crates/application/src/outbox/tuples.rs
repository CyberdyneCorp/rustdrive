//! The relationships the tree and the drives imply (design D-2.2, D-2.4, decision B3), and
//! how they are enqueued.
//!
//! - Every node has one `parent`: its folder, or its drive for a drive root.
//! - A drive's organizer (the owner, for a personal drive) is `drive#organizer`.
//! - A shared-drive member is `drive#member` plus an `editor` grant on the drive's root folder,
//!   so phase-1 members keep write access.

use std::collections::BTreeSet;

use rustdrive_domain::rebac::MAX_WRITE_OPS;
use rustdrive_domain::{
    Drive, DriveKind, DriveRole, Node, NodeId, ObjectRef, Relationship, RelationshipBatch,
    RelationshipOp, ScopedSubject, ShareRole, Subject, SubjectId, SubjectRecord, TenantId,
};

use crate::error::AppError;
use crate::ports::{NodeLink, OutboxId};
use crate::uow::Tx;

/// The `parent` relationship of `node`.
pub fn parent_of(node: &Node) -> Result<Relationship, AppError> {
    parent_of_link(&NodeLink {
        tenant: node.tenant,
        id: node.id,
        drive: node.drive,
        parent: node.parent,
        folder: node.is_folder(),
    })
}

/// The `parent` relationship of a node as the backfill reads it.
pub fn parent_of_link(link: &NodeLink) -> Result<Relationship, AppError> {
    let child = if link.folder {
        ObjectRef::folder(link.tenant, link.id)
    } else {
        ObjectRef::file(link.tenant, link.id)
    };
    let parent = match link.parent {
        Some(folder) => ObjectRef::folder(link.tenant, folder),
        None => ObjectRef::drive(link.tenant, link.drive),
    };
    Ok(Relationship::parent(child, parent)?)
}

/// The rewrite of `node`'s `parent` from `from` to its current parent (a move or a restore to
/// another folder): one delete and one write, delivered in one batch.
pub fn reparent(node: &Node, from: NodeId) -> Result<Vec<RelationshipOp>, AppError> {
    let before = Node {
        parent: Some(from),
        ..node.clone()
    };
    Ok(change(&[parent_of(&before)?], &[parent_of(node)?]))
}

/// The relationships of a new drive: its organizer and its root's `parent`.
pub fn new_drive(drive: &Drive) -> Result<Vec<Relationship>, AppError> {
    let organizer = match &drive.kind {
        DriveKind::Personal { owner } => owner,
        DriveKind::Shared => &drive.created_by,
    };
    let mut out = drive_role(drive, organizer, DriveRole::Organizer)?;
    out.push(Relationship::parent(
        ObjectRef::folder(drive.tenant, drive.root),
        ObjectRef::drive(drive.tenant, drive.id),
    )?);
    Ok(out)
}

/// What a drive role is in the graph: `organizer`, or `member` plus `editor` on the root.
pub fn drive_role(
    drive: &Drive,
    subject: &SubjectId,
    role: DriveRole,
) -> Result<Vec<Relationship>, AppError> {
    let user = user_in(drive.tenant, subject)?;
    let object = ObjectRef::drive(drive.tenant, drive.id);
    let mut out = vec![Relationship::drive_role(object, role, &user)?];
    if role == DriveRole::Member {
        let root = ObjectRef::folder(drive.tenant, drive.root);
        out.push(Relationship::grant(root, ShareRole::Editor, &user)?);
    }
    Ok(out)
}

/// A change of `subject`'s role on a drive (`None`: not a member).
pub fn membership_change(
    drive: &Drive,
    subject: &SubjectId,
    before: Option<DriveRole>,
    after: Option<DriveRole>,
) -> Result<Vec<RelationshipOp>, AppError> {
    let tuples = |role: Option<DriveRole>| match role {
        Some(role) => drive_role(drive, subject, role),
        None => Ok(Vec::new()),
    };
    Ok(change(&tuples(before)?, &tuples(after)?))
}

/// Deletes what is in `before` only and writes what is in `after` only.
pub fn change(before: &[Relationship], after: &[Relationship]) -> Vec<RelationshipOp> {
    let old: BTreeSet<&Relationship> = before.iter().collect();
    let new: BTreeSet<&Relationship> = after.iter().collect();
    let deletes = old
        .difference(&new)
        .map(|r| RelationshipOp::Delete((*r).clone()));
    let writes = new
        .difference(&old)
        .map(|r| RelationshipOp::Write((*r).clone()));
    deletes.chain(writes).collect()
}

/// Writes of every relationship in `relationships`.
pub fn writes(relationships: Vec<Relationship>) -> Vec<RelationshipOp> {
    relationships
        .into_iter()
        .map(RelationshipOp::Write)
        .collect()
}

/// Enqueues `ops` in batches of at most 100 operations, in order; nothing for no operations.
/// The caller delivers the returned entries after its commit
/// ([`super::Relationships::deliver`]).
pub async fn enqueue(tx: &mut dyn Tx, ops: Vec<RelationshipOp>) -> Result<Vec<OutboxId>, AppError> {
    let mut ids = Vec::new();
    for chunk in ops.chunks(MAX_WRITE_OPS) {
        let batch = RelationshipBatch::new(chunk.to_vec())?;
        ids.push(tx.outbox().enqueue(&batch).await?);
    }
    Ok(ids)
}

/// Enqueues the `parent` of each new node (a create, an upload of a new file, a copy).
pub async fn enqueue_parents(tx: &mut dyn Tx, nodes: &[Node]) -> Result<Vec<OutboxId>, AppError> {
    let parents = nodes.iter().map(parent_of).collect::<Result<_, _>>()?;
    enqueue(tx, writes(parents)).await
}

/// A user named by a tenant-scoped row (a drive member, a drive owner). Phase 1 keeps users
/// as identity-provider subjects within the tenant, so the row is the tenant-scoped lookup.
fn user_in(tenant: TenantId, subject: &SubjectId) -> Result<ScopedSubject, AppError> {
    let record = SubjectRecord {
        tenant,
        subject: Subject::User(subject.clone()),
    };
    Ok(ScopedSubject::resolve(tenant, Some(record))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::Relation;

    use crate::fakes::FakeWorld;

    #[tokio::test]
    async fn a_member_is_a_drive_member_and_an_editor_of_the_root() {
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "olga").await;
        let bob = SubjectId::new("bob");

        let member = drive_role(&drive, &bob, DriveRole::Member).unwrap();
        let relations: Vec<(ObjectRef, Relation)> =
            member.iter().map(|r| (r.object(), r.relation())).collect();
        assert_eq!(
            relations,
            [
                (ObjectRef::drive(drive.tenant, drive.id), Relation::Member),
                (ObjectRef::node(&root), Relation::Editor),
            ]
        );

        let promoted = membership_change(
            &drive,
            &bob,
            Some(DriveRole::Member),
            Some(DriveRole::Organizer),
        )
        .unwrap();
        let deletes = promoted
            .iter()
            .filter(|op| matches!(op, RelationshipOp::Delete(_)))
            .count();
        assert_eq!((promoted.len(), deletes), (3, 2));
        let same = membership_change(
            &drive,
            &bob,
            Some(DriveRole::Member),
            Some(DriveRole::Member),
        );
        assert_eq!(same.unwrap(), []);
    }

    #[tokio::test]
    async fn a_new_drive_has_its_organizer_and_its_root_in_the_graph() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let tuples = new_drive(&drive).unwrap();
        assert_eq!(tuples.len(), 2);
        assert_eq!(tuples[0].relation(), Relation::Organizer);
        assert_eq!(tuples[1], parent_of(&root).unwrap());
    }

    #[tokio::test]
    async fn a_reparent_deletes_the_old_parent_and_writes_the_new_one() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let folder = NodeId::from_uuid(uuid::Uuid::from_u128(77));
        let node = Node {
            parent: Some(folder),
            depth: 1,
            ..root.clone()
        };
        let ops = reparent(&node, root.id).unwrap();
        assert_eq!(ops.len(), 2);
        let RelationshipOp::Delete(old) = &ops[0] else {
            panic!("the old parent is deleted first: {ops:?}");
        };
        assert_eq!(
            old.subject(),
            &rustdrive_domain::RelSubject::Object(ObjectRef::folder(root.tenant, root.id))
        );
    }
}
