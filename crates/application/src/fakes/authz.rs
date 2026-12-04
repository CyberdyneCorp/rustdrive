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
        let drive = state
            .tree
            .nodes
            .get(&node)
            .filter(|n| n.tenant == ctx.tenant)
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
