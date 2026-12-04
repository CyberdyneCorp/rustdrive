//! The relationships that express phase-1 access in the `ReBAC` graph (design D-2.2, B2, B3).
//!
//! The outbox writers and the `rebac_backfill` job write exactly these tuples, and the test
//! harness ([`crate::fakes::MirroredRebac`]) derives its graph from them, so the phase-1
//! use-case suites run unchanged over `RebacAuthz`:
//!
//! | Phase-1 fact | Relationships | Access |
//! | --- | --- | --- |
//! | owner of a personal drive | `drive#organizer` | `manage` |
//! | shared-drive organizer | `drive#organizer` | `manage` |
//! | shared-drive member | `drive#member` and `editor` on the drive's root folder | `read` on the drive, `write` on every node |
//! | a node in a folder | `node#parent@folder` | inherits the folder's |
//! | a drive's root folder | `folder#parent@drive` | inherits the drive's |

use rustdrive_domain::{
    Drive, DriveKind, DriveRole, Node, ObjectRef, Relationship, ScopedSubject, ShareRole, Subject,
    SubjectId, SubjectRecord,
};

use crate::error::AppError;

/// The relationships a phase-1 membership row gives `member` on `drive`.
pub fn membership(
    drive: &Drive,
    member: &SubjectId,
    role: DriveRole,
) -> Result<Vec<Relationship>, AppError> {
    let user = user_of(drive, member)?;
    let drive_ref = ObjectRef::drive(drive.tenant, drive.id);
    let mut out = vec![Relationship::drive_role(drive_ref, role, &user)?];
    if role == DriveRole::Member {
        let root = ObjectRef::folder(drive.tenant, drive.root);
        out.push(Relationship::grant(root, ShareRole::Editor, &user)?);
    }
    Ok(out)
}

/// The owner of a personal drive organizes it; a shared drive has no implicit relationship.
pub fn ownership(drive: &Drive) -> Result<Vec<Relationship>, AppError> {
    match &drive.kind {
        DriveKind::Personal { owner } => membership(drive, owner, DriveRole::Organizer),
        DriveKind::Shared => Ok(Vec::new()),
    }
}

/// `node`'s `parent` tuple: its folder, or the drive for a drive's root folder.
pub fn parent(node: &Node) -> Result<Relationship, AppError> {
    Ok(Relationship::parent(
        ObjectRef::node(node),
        parent_object(node),
    )?)
}

/// What `node` inherits from: its parent folder, or its drive for a root folder.
pub fn parent_object(node: &Node) -> ObjectRef {
    match node.parent {
        Some(folder) => ObjectRef::folder(node.tenant, folder),
        None => ObjectRef::drive(node.tenant, node.drive),
    }
}

/// A user named by one of `drive`'s own rows, so in the drive's tenant.
pub(crate) fn user_of(drive: &Drive, user: &SubjectId) -> Result<ScopedSubject, AppError> {
    let record = SubjectRecord {
        tenant: drive.tenant,
        subject: Subject::User(user.clone()),
    };
    Ok(ScopedSubject::resolve(drive.tenant, Some(record))?)
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{Access, NodeId, RelSubject, Relation};

    use super::*;
    use crate::fakes::{FakeRebac, FakeWorld};
    use crate::ports::RebacPort;

    async fn level(rebac: &FakeRebac, drive: &Drive, who: &str, object: ObjectRef) -> Access {
        let mut best = None;
        for access in Access::ALL {
            let check =
                rustdrive_domain::Check::new(drive.tenant, SubjectId::new(who), access, object)
                    .unwrap();
            if rebac.check(&check).await.unwrap().allowed().unwrap() {
                best = Some(access);
            }
        }
        best.unwrap_or_else(|| panic!("{who} cannot read {object:?}"))
    }

    /// B2: phase-1 shared-drive members keep `write` on every node; organizers manage.
    #[tokio::test]
    async fn phase_1_members_keep_write_and_organizers_manage() {
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "olga").await;
        let mut folder = root.clone();
        folder.id = NodeId::from_uuid(uuid::Uuid::from_u128(0xF));
        folder.parent = Some(root.id);
        let rebac = FakeRebac::default();
        rebac.seed(membership(&drive, &SubjectId::new("bob"), DriveRole::Member).unwrap());
        rebac.seed(membership(&drive, &SubjectId::new("olga"), DriveRole::Organizer).unwrap());
        rebac.seed([parent(&root).unwrap(), parent(&folder).unwrap()]);

        let drive_ref = ObjectRef::drive(drive.tenant, drive.id);
        let nested = ObjectRef::node(&folder);
        assert_eq!(level(&rebac, &drive, "bob", drive_ref).await, Access::Read);
        assert_eq!(level(&rebac, &drive, "bob", nested).await, Access::Write);
        assert_eq!(
            level(&rebac, &drive, "olga", drive_ref).await,
            Access::Manage
        );
        assert_eq!(level(&rebac, &drive, "olga", nested).await, Access::Manage);
    }

    #[tokio::test]
    async fn personal_owners_organize_and_roots_hang_off_their_drive() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let owned = ownership(&drive).unwrap();
        assert_eq!(owned.len(), 1);
        assert_eq!(owned[0].relation(), Relation::Organizer);
        assert_eq!(
            owned[0].subject(),
            &RelSubject::User(SubjectId::new("alice"))
        );
        let (shared, _) = world.shared_drive("Team", "olga").await;
        assert_eq!(ownership(&shared).unwrap(), Vec::<Relationship>::new());
        assert_eq!(
            parent(&root).unwrap().subject(),
            &RelSubject::Object(ObjectRef::drive(drive.tenant, drive.id))
        );
    }
}
