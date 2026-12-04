//! [`AuthzPort`] answered by the `ReBAC` graph (decision B1).
//!
//! Use cases keep asking `AuthzPort` for an access level. This adapter turns each question into
//! bulk checks of the four permissions on the node's or drive's object and returns the highest
//! one allowed, so one round trip answers a single object (W2-AUTHZ refines it: the
//! parent-readable listing shortcut, caching through [`super::CachedRebac`], quarantine).
//!
//! It fails closed: an undetermined decision or an unreachable graph is 503 `unavailable`,
//! never a denial and never an allow.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_domain::rebac::{MAX_BULK_CHECKS, MAX_LOOKUP_PAGE, MAX_LOOKUP_RESULTS};
use rustdrive_domain::{
    Access, BulkCheck, DomainError, DriveId, Lookup, NodeId, ObjectRef, ObjectType,
};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::{AuthzPort, Decision, LookupPage, RebacPort};
use crate::uow::UnitOfWork;

/// Objects per bulk check: each needs one item per access level.
const OBJECTS_PER_BULK: usize = MAX_BULK_CHECKS / Access::ALL.len();

/// `AuthzPort` over a [`RebacPort`]; reads nodes through `uow` to learn their object type.
#[derive(Debug, Clone)]
pub struct RebacAuthz {
    rebac: Arc<dyn RebacPort>,
    uow: Arc<dyn UnitOfWork>,
}

impl RebacAuthz {
    pub fn new(rebac: Arc<dyn RebacPort>, uow: Arc<dyn UnitOfWork>) -> Self {
        Self { rebac, uow }
    }

    /// The caller's highest access level on each object, in input order. An object of another
    /// tenant is `None` without a port call (task 2.6).
    pub async fn access_to(
        &self,
        ctx: &RequestContext,
        objects: &[ObjectRef],
    ) -> Result<Vec<Option<Access>>, AppError> {
        let mut out = vec![None; objects.len()];
        let own: Vec<(usize, ObjectRef)> = objects
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, o)| o.tenant == ctx.tenant)
            .collect();
        for chunk in own.chunks(OBJECTS_PER_BULK) {
            let only: Vec<ObjectRef> = chunk.iter().map(|(_, o)| *o).collect();
            let levels = self.highest(ctx, &only).await?;
            for ((index, _), level) in chunk.iter().zip(levels) {
                out[*index] = level;
            }
        }
        Ok(out)
    }

    /// One bulk check of every level on up to 25 objects.
    async fn highest(
        &self,
        ctx: &RequestContext,
        objects: &[ObjectRef],
    ) -> Result<Vec<Option<Access>>, AppError> {
        let items = objects
            .iter()
            .flat_map(|o| Access::ALL.map(|level| (*o, level)))
            .collect();
        let bulk = BulkCheck::new(ctx.tenant, ctx.subject.clone(), items).map_err(cross_tenant)?;
        let decisions = self.rebac.check_bulk(&bulk).await?;
        decisions
            .chunks(Access::ALL.len())
            .map(highest_allowed)
            .collect()
    }

    async fn node_objects(
        &self,
        ctx: &RequestContext,
        nodes: &[NodeId],
    ) -> Result<Vec<Option<ObjectRef>>, AppError> {
        let mut tx = self.uow.begin().await?;
        let mut out = Vec::with_capacity(nodes.len());
        for id in nodes {
            let node = tx.tree().get(ctx.tenant, *id).await?;
            out.push(node.as_ref().map(ObjectRef::node));
        }
        tx.rollback().await?;
        Ok(out)
    }
}

/// The highest level whose decision is an allow; an undetermined one fails the whole answer.
fn highest_allowed(decisions: &[Decision]) -> Result<Option<Access>, AppError> {
    let mut best = None;
    for (level, decision) in Access::ALL.iter().zip(decisions) {
        if decision.allowed().map_err(AppError::from)? {
            best = Some(*level);
        }
    }
    Ok(best)
}

fn cross_tenant(err: DomainError) -> AppError {
    match err {
        DomainError::CrossTenant => AppError::not_found(),
        other => other.into(),
    }
}

#[async_trait]
impl AuthzPort for RebacAuthz {
    async fn node_access(
        &self,
        ctx: &RequestContext,
        node: NodeId,
    ) -> Result<Option<Access>, AppError> {
        Ok(self.nodes_access(ctx, &[node]).await?.pop().flatten())
    }

    async fn nodes_access(
        &self,
        ctx: &RequestContext,
        nodes: &[NodeId],
    ) -> Result<Vec<Option<Access>>, AppError> {
        let objects = self.node_objects(ctx, nodes).await?;
        let known: Vec<ObjectRef> = objects.iter().flatten().copied().collect();
        let mut levels = self.access_to(ctx, &known).await?.into_iter();
        Ok(objects
            .iter()
            .map(|o| o.and_then(|_| levels.next().flatten()))
            .collect())
    }

    async fn drive_access(
        &self,
        ctx: &RequestContext,
        drive: DriveId,
    ) -> Result<Option<Access>, AppError> {
        let object = ObjectRef::drive(ctx.tenant, drive);
        Ok(self.access_to(ctx, &[object]).await?.pop().flatten())
    }

    async fn readable_drives(
        &self,
        ctx: &RequestContext,
    ) -> Result<Vec<(DriveId, Access)>, AppError> {
        let lookup = Lookup {
            tenant: ctx.tenant,
            user: ctx.subject.clone(),
            ty: ObjectType::Drive,
            permission: Access::Read,
        };
        let mut drives = Vec::new();
        let mut page = LookupPage::first(MAX_LOOKUP_PAGE);
        loop {
            let found = self.rebac.lookup_resources(&lookup, &page).await?;
            drives.extend(found.objects);
            match found.next {
                Some(after) if drives.len() < MAX_LOOKUP_RESULTS => {
                    page = LookupPage::after(after, page.limit);
                }
                _ => break,
            }
        }
        let levels = self.access_to(ctx, &drives).await?;
        Ok(drives
            .iter()
            .zip(levels)
            .filter_map(|(d, level)| level.map(|l| (DriveId::from_uuid(d.id), l)))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::{
        DriveRole, Relationship, ScopedSubject, ShareRole, Subject, SubjectId, TenantId,
    };
    use uuid::Uuid;

    use crate::error::ErrorCode;
    use crate::fakes::{FakeRebac, FakeWorld};

    struct Fixture {
        world: FakeWorld,
        rebac: Arc<FakeRebac>,
        authz: RebacAuthz,
    }

    fn fixture() -> Fixture {
        let world = FakeWorld::new();
        let rebac = Arc::new(FakeRebac::default());
        let authz = RebacAuthz::new(rebac.clone(), world.uow.clone());
        Fixture {
            world,
            rebac,
            authz,
        }
    }

    fn user(world: &FakeWorld, name: &str) -> ScopedSubject {
        ScopedSubject::new(world.tenant(), Subject::User(SubjectId::new(name)))
    }

    #[tokio::test]
    async fn the_highest_granted_level_is_the_access() {
        let f = fixture();
        let (drive, root) = f.world.personal_drive("alice").await;
        let t = f.world.tenant();
        let drive_ref = ObjectRef::drive(t, drive.id);
        let root_ref = ObjectRef::node(&root);
        f.rebac.seed([
            Relationship::parent(root_ref, drive_ref).unwrap(),
            Relationship::drive_role(drive_ref, DriveRole::Organizer, &user(&f.world, "alice"))
                .unwrap(),
            Relationship::grant(root_ref, ShareRole::Commenter, &user(&f.world, "bob")).unwrap(),
        ]);

        let alice = f.world.ctx("alice");
        let bob = f.world.ctx("bob");
        assert_eq!(
            f.authz.node_access(&alice, root.id).await.unwrap(),
            Some(Access::Manage)
        );
        assert_eq!(
            f.authz.node_access(&bob, root.id).await.unwrap(),
            Some(Access::Comment)
        );
        assert_eq!(f.authz.drive_access(&bob, drive.id).await.unwrap(), None);
        assert_eq!(
            f.authz.readable_drives(&alice).await.unwrap(),
            [(drive.id, Access::Manage)]
        );
        let missing = NodeId::from_uuid(Uuid::from_u128(0xDEAD));
        assert_eq!(
            f.authz
                .nodes_access(&bob, &[missing, root.id])
                .await
                .unwrap(),
            [None, Some(Access::Comment)]
        );
    }

    #[tokio::test]
    async fn an_unreachable_graph_is_unavailable_never_a_denial() {
        let f = fixture();
        let (_, root) = f.world.personal_drive("alice").await;
        f.rebac.set_unavailable(true);
        let err = f
            .authz
            .node_access(&f.world.ctx("alice"), root.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
    }

    /// Task 2.6: an object of another tenant is refused before the port is called.
    #[tokio::test]
    async fn cross_tenant_objects_never_reach_the_port() {
        let f = fixture();
        let ctx = f.world.ctx("alice");
        let theirs = ObjectRef::file(
            TenantId::from_uuid(Uuid::from_u128(0xB)),
            NodeId::from_uuid(Uuid::from_u128(1)),
        );
        assert_eq!(f.authz.access_to(&ctx, &[theirs]).await.unwrap(), [None]);
        let foreign = DriveId::from_uuid(Uuid::from_u128(2));
        let mut other = ctx.clone();
        other.tenant = f.world.other_tenant();
        assert!(Relationship::grant(theirs, ShareRole::Viewer, &user(&f.world, "bob")).is_err());
        assert_eq!(f.rebac.calls(), 0, "the port was never called");
        // The caller's own tenant still reaches the port.
        f.authz.drive_access(&other, foreign).await.unwrap();
        assert_eq!(f.rebac.calls(), 1);
    }
}
