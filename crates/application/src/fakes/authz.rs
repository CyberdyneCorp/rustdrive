use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use rustdrive_domain::{Access, DriveId, DriveKind, NodeId, SubjectId, TenantId};
use tokio::sync::Mutex;

use super::FakeState;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::AuthzPort;

/// The phase-1 access rule over the fake database: personal-drive owner ⇒ manage, shared-drive
/// organizer ⇒ manage, member ⇒ write. [`FakeAuthz::grant_drive`] overrides it per subject.
///
/// It reads the shared fake state, so call it before beginning a transaction (as use cases
/// must anyway).
#[derive(Debug)]
pub struct FakeAuthz {
    db: Arc<Mutex<FakeState>>,
    overrides: StdMutex<HashMap<(SubjectId, DriveId), Access>>,
}

impl FakeAuthz {
    pub fn new(db: Arc<Mutex<FakeState>>) -> Self {
        Self {
            db,
            overrides: StdMutex::default(),
        }
    }

    /// Gives `subject` exactly `access` to `drive`, whatever the membership says.
    pub fn grant_drive(&self, subject: &str, drive: DriveId, access: Access) {
        self.overrides
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((SubjectId::new(subject), drive), access);
    }

    /// Every [`Self::grant_drive`] override, for fakes that mirror this rule.
    pub(crate) fn overrides(&self) -> Vec<(SubjectId, DriveId, Access)> {
        self.overrides
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|((who, drive), access)| (who.clone(), *drive, *access))
            .collect()
    }

    fn decide(
        &self,
        state: &FakeState,
        tenant: TenantId,
        who: &SubjectId,
        drive: DriveId,
    ) -> Option<Access> {
        let drive = state.drives.find(tenant, drive)?;
        let overrides = self
            .overrides
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(access) = overrides.get(&(who.clone(), drive.id)) {
            return Some(*access);
        }
        match &drive.kind {
            DriveKind::Personal { owner } => (owner == who).then_some(Access::Manage),
            DriveKind::Shared => state
                .drives
                .members
                .get(&(drive.id, who.clone()))
                .map(|m| m.role.access()),
        }
    }
}

#[async_trait]
impl AuthzPort for FakeAuthz {
    async fn node_access(
        &self,
        ctx: &RequestContext,
        node: NodeId,
    ) -> Result<Option<Access>, AppError> {
        let state = self.db.lock().await;
        // Like the Postgres adapter, a quarantined node (decision B9) gives no access.
        let drive = state
            .tree
            .nodes
            .get(&node)
            .filter(|n| n.tenant == ctx.tenant && !state.tree.quarantined.contains(&n.id))
            .map(|n| n.drive);
        Ok(drive.and_then(|d| self.decide(&state, ctx.tenant, &ctx.subject, d)))
    }

    async fn drive_access(
        &self,
        ctx: &RequestContext,
        drive: DriveId,
    ) -> Result<Option<Access>, AppError> {
        let state = self.db.lock().await;
        Ok(self.decide(&state, ctx.tenant, &ctx.subject, drive))
    }

    async fn readable_drives(
        &self,
        ctx: &RequestContext,
    ) -> Result<Vec<(DriveId, Access)>, AppError> {
        let state = self.db.lock().await;
        Ok(state
            .drives
            .drives
            .keys()
            .filter_map(|d| {
                self.decide(&state, ctx.tenant, &ctx.subject, *d)
                    .map(|a| (*d, a))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::Access;

    use crate::fakes::FakeWorld;
    use crate::ports::AuthzPort;
    use crate::uow::UnitOfWork;

    /// The trait's default: each user's own phase-1 access, one at a time.
    #[tokio::test]
    async fn readers_among_follows_each_users_drive_membership() {
        use rustdrive_domain::{DriveRole, NodeId, SubjectId};
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "alice").await;
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        let users = ["bob", "carol"].map(SubjectId::new);
        let alice = world.ctx("alice");
        let readers = world.authz.readers_among(&alice, root.id, &users);
        assert_eq!(readers.await.unwrap(), [true, false]);
        let missing = NodeId::from_uuid(uuid::Uuid::from_u128(0xDEAD));
        let none = world.authz.readers_among(&alice, missing, &users);
        assert_eq!(none.await.unwrap(), [false, false]);
    }

    #[tokio::test]
    async fn a_quarantined_node_gives_no_access_until_released() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let authz = &world.authz;
        assert_eq!(
            authz.node_access(&ctx, root.id).await.unwrap(),
            Some(Access::Manage)
        );

        let mut tx = world.uow.begin().await.unwrap();
        tx.tree().quarantine(world.tenant(), root.id).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(authz.node_access(&ctx, root.id).await.unwrap(), None);
        assert_eq!(authz.nodes_access(&ctx, &[root.id]).await.unwrap(), [None]);

        let mut tx = world.uow.begin().await.unwrap();
        tx.tree()
            .release_quarantine(world.tenant(), root.id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            authz.node_access(&ctx, root.id).await.unwrap(),
            Some(Access::Manage)
        );
    }
}
