use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use rustdrive_domain::{
    Access, BulkCheck, Check, Drive, DriveId, DriveRole, Lookup, ObjectRef, Relationship,
    RelationshipBatch, ShareRole, SubjectId,
};
use tokio::sync::Mutex;

use super::{FakeAuthz, FakeRebac, FakeState};
use crate::authz::relationships;
use crate::error::AppError;
use crate::ports::{Decision, LookupPage, RebacError, RebacPort, ResourcePage};
use crate::usecases::sharing::tuples as sharing;

/// A [`FakeRebac`] whose graph mirrors the fake database: every answer is computed over the
/// relationships the outbox and `rebac_backfill` write for the current drives, memberships and
/// nodes ([`crate::authz::relationships`]), plus whatever a test seeded or wrote through the
/// port. With it, the phase-1 use-case suites run over `RebacAuthz` unchanged
/// (`RUSTDRIVE_TEST_AUTHZ=rebac`, see [`super::TestAuthz`]).
///
/// A [`FakeAuthz::grant_drive`] override replaces the subject's membership tuples on that drive
/// with the ones of the overriding level: `read` is `drive#member`, `comment` and `write` add a
/// `commenter` or `editor` grant on the root folder, `manage` is `drive#organizer`.
///
/// Like [`FakeAuthz`], it reads the shared fake state, so call it outside a transaction.
///
/// Direct grants and group memberships are mirrored too ([`crate::usecases::sharing`]), and
/// every user who joined a tenant ([`super::FakeWorld::join`]) is a member of its organization.
///
/// Limitation: the graph is rebuilt from the database on every call, and deleting a mirrored
/// tuple has no effect, so the graph always agrees with the database. Suites run over it prove
/// `RebacAuthz`'s decisions, not the relationship writes: a missing, late or misordered outbox
/// write, or a compensation that leaves tuples behind, goes unnoticed. Test those (revocation,
/// outbox delivery) against a plain [`FakeRebac`] fed only by the writes under test.
#[derive(Debug)]
pub struct MirroredRebac {
    db: Arc<Mutex<FakeState>>,
    authz: Arc<FakeAuthz>,
    /// Relationships seeded or written by tests, on top of the mirrored ones.
    written: FakeRebac,
    calls: AtomicUsize,
    unavailable: AtomicBool,
}

impl MirroredRebac {
    pub fn new(db: Arc<Mutex<FakeState>>, authz: Arc<FakeAuthz>) -> Self {
        Self {
            db,
            authz,
            written: FakeRebac::default(),
            calls: AtomicUsize::new(0),
            unavailable: AtomicBool::new(false),
        }
    }

    /// Adds relationships beyond the mirrored ones (direct grants, groups).
    pub fn seed(&self, relationships: impl IntoIterator<Item = Relationship>) {
        self.written.seed(relationships);
    }

    /// Port calls so far.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// While set, every call fails with [`RebacError::Unavailable`], as when Pyloros is down.
    pub fn set_unavailable(&self, down: bool) {
        self.unavailable.store(down, Ordering::SeqCst);
    }

    /// The graph as it stands now: the mirrored relationships and the written ones.
    pub async fn graph(&self) -> Result<FakeRebac, AppError> {
        let state = self.db.lock().await;
        let graph = FakeRebac::default();
        graph.seed(mirrored(&state, &self.authz.overrides())?);
        graph.seed(self.written.relationships());
        // Pyloros knows organization memberships itself: everyone who signed in to a tenant
        // belongs to its organization.
        for (tenant, user) in state.members.users.keys() {
            if let Some(tenant) = state.tenants.tenants.get(tenant) {
                graph.add_org_member(&tenant.org, user);
            }
        }
        Ok(graph)
    }

    async fn enter(&self) -> Result<FakeRebac, RebacError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(RebacError::Unavailable("fake Pyloros is down".into()));
        }
        self.graph()
            .await
            .map_err(|e| RebacError::Rejected(e.to_string()))
    }
}

#[async_trait]
impl RebacPort for MirroredRebac {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        self.enter().await?.check(check).await
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        self.enter().await?.check_bulk(checks).await
    }

    async fn lookup_resources(
        &self,
        lookup: &Lookup,
        page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        self.enter().await?.lookup_resources(lookup, page).await
    }

    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
        self.enter().await?;
        self.written.write(batch).await
    }
}

type Overrides = [(SubjectId, DriveId, Access)];

/// The relationships the outbox would have written for `state`.
fn mirrored(state: &FakeState, overrides: &Overrides) -> Result<Vec<Relationship>, AppError> {
    let mut out = Vec::new();
    for drive in state.drives.drives.values() {
        out.extend(drive_relationships(state, drive, overrides)?);
    }
    for node in state.tree.nodes.values() {
        out.push(relationships::parent(node)?);
    }
    out.extend(sharing_relationships(state)?);
    Ok(out)
}

/// The grants and group memberships of the database, as the sharing use cases write them.
fn sharing_relationships(state: &FakeState) -> Result<Vec<Relationship>, AppError> {
    let mut out = Vec::new();
    for grant in state.permissions.grants.values() {
        if let Some(node) = state.tree.nodes.get(&grant.node) {
            out.push(sharing::grant_tuple(grant, node.kind)?);
        }
    }
    for member in state.groups.members.values() {
        out.push(sharing::member_tuple(member)?);
    }
    Ok(out)
}

fn drive_relationships(
    state: &FakeState,
    drive: &Drive,
    overrides: &Overrides,
) -> Result<Vec<Relationship>, AppError> {
    let overridden: BTreeSet<&SubjectId> = overrides
        .iter()
        .filter(|(_, d, _)| *d == drive.id)
        .map(|(who, _, _)| who)
        .collect();
    let mut out = Vec::new();
    if !drive_owner(drive).is_some_and(|owner| overridden.contains(owner)) {
        out.extend(relationships::ownership(drive)?);
    }
    let members = state
        .drives
        .members
        .values()
        .filter(|m| m.drive == drive.id && !overridden.contains(&m.subject));
    for member in members {
        out.extend(relationships::membership(
            drive,
            &member.subject,
            member.role,
        )?);
    }
    for (who, _, access) in overrides.iter().filter(|(_, d, _)| *d == drive.id) {
        out.extend(of_level(drive, who, *access)?);
    }
    Ok(out)
}

fn drive_owner(drive: &Drive) -> Option<&SubjectId> {
    match &drive.kind {
        rustdrive_domain::DriveKind::Personal { owner } => Some(owner),
        rustdrive_domain::DriveKind::Shared => None,
    }
}

/// The drive tuples that give `who` exactly `access` on every node of `drive`.
fn of_level(drive: &Drive, who: &SubjectId, access: Access) -> Result<Vec<Relationship>, AppError> {
    let member = relationships::membership(drive, who, DriveRole::Member)?;
    let root = ObjectRef::folder(drive.tenant, drive.root);
    let user = relationships::user_of(drive, who)?;
    Ok(match access {
        Access::Manage => relationships::membership(drive, who, DriveRole::Organizer)?,
        Access::Write => member,
        Access::Comment => vec![
            member[0].clone(),
            Relationship::grant(root, ShareRole::Commenter, &user)?,
        ],
        Access::Read => vec![member[0].clone()],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeWorld;

    fn read(world: &FakeWorld, who: &str, object: ObjectRef) -> Check {
        Check::new(world.tenant(), SubjectId::new(who), Access::Read, object).unwrap()
    }

    #[tokio::test]
    async fn the_graph_follows_the_database_and_the_overrides() {
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "olga").await;
        let rebac = MirroredRebac::new(world.uow.shared_state(), world.authz.clone());
        let check = read(&world, "bob", ObjectRef::node(&root));
        assert_eq!(rebac.check(&check).await.unwrap(), Decision::Denied);

        world.add_member(drive.id, "bob", DriveRole::Member).await;
        assert_eq!(rebac.check(&check).await.unwrap(), Decision::Allowed);

        let write = Check::new(
            world.tenant(),
            SubjectId::new("bob"),
            Access::Write,
            ObjectRef::node(&root),
        )
        .unwrap();
        assert_eq!(rebac.check(&write).await.unwrap(), Decision::Allowed);
        world.authz.grant_drive("bob", drive.id, Access::Read);
        assert_eq!(rebac.check(&write).await.unwrap(), Decision::Denied);
        assert_eq!(rebac.check(&check).await.unwrap(), Decision::Allowed);
        assert_eq!(rebac.calls(), 5);
    }

    #[tokio::test]
    async fn written_relationships_add_to_the_mirror_and_outages_fail() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let rebac = MirroredRebac::new(world.uow.shared_state(), world.authz.clone());
        let bob = rustdrive_domain::ScopedSubject::caller(world.tenant(), SubjectId::new("bob"));
        let grant = Relationship::grant(ObjectRef::node(&root), ShareRole::Viewer, &bob).unwrap();
        let batch =
            RelationshipBatch::new(vec![rustdrive_domain::RelationshipOp::Write(grant)]).unwrap();
        rebac.write(&batch).await.unwrap();
        let check = read(&world, "bob", ObjectRef::node(&root));
        assert_eq!(rebac.check(&check).await.unwrap(), Decision::Allowed);

        rebac.set_unavailable(true);
        assert!(matches!(
            rebac.check(&check).await,
            Err(RebacError::Unavailable(_))
        ));
    }
}
