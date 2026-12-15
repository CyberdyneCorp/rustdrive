use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use rustdrive_domain::{Role, SubjectId, TenantId};

use crate::error::AppError;
use crate::ports::{RoleDirectory, RoleGrant};

/// Answers [`Role::Member`] for everyone unless told otherwise; [`Self::go_down`] makes every
/// lookup `unavailable`, as an unreachable Pyloros would.
#[derive(Debug, Default)]
pub struct FakeRoleDirectory {
    grants: Mutex<BTreeMap<(TenantId, SubjectId), RoleGrant>>,
    down: Mutex<bool>,
}

impl FakeRoleDirectory {
    pub fn set(&self, tenant: TenantId, subject: &str, roles: &[Role]) {
        let grant = RoleGrant::of_roles(roles.iter().copied());
        let mut grants = self
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        grants.insert((tenant, SubjectId::new(subject)), grant);
    }

    /// Gives `subject` exactly `grant` (roles and permissions, as `org_permissions` may add).
    pub fn set_grant(&self, tenant: TenantId, subject: &str, grant: RoleGrant) {
        let mut grants = self
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        grants.insert((tenant, SubjectId::new(subject)), grant);
    }

    pub fn go_down(&self) {
        *self
            .down
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
    }
}

#[async_trait]
impl RoleDirectory for FakeRoleDirectory {
    async fn roles_of(&self, tenant: TenantId, subject: &SubjectId) -> Result<RoleGrant, AppError> {
        if *self
            .down
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return Err(AppError::unavailable("the role directory is unreachable"));
        }
        let grants = self
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(grants
            .get(&(tenant, subject.clone()))
            .cloned()
            .unwrap_or_else(|| RoleGrant::of_roles([Role::Member])))
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::error::ErrorCode;

    #[tokio::test]
    async fn answers_members_by_default_overrides_and_outages() {
        let directory = FakeRoleDirectory::default();
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let alice = SubjectId::new("alice");
        let grant = directory.roles_of(tenant, &alice).await.unwrap();
        assert!(grant.roles.contains(&Role::Member));
        directory.set(tenant, "alice", &[Role::Guest]);
        let grant = directory.roles_of(tenant, &alice).await.unwrap();
        assert_eq!(grant.roles.into_iter().collect::<Vec<_>>(), [Role::Guest]);
        directory.go_down();
        let err = directory.roles_of(tenant, &alice).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
    }
}
